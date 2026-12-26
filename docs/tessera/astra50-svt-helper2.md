# Shared AV1 input and rate evidence, second pass

## Before implementation

Base aba7cc41c on the fork. The integration log through 01:40 IST and
[the earlier design](astra20-svt.md) already cover SVT1, P4/6/8/10 and
a single-preset log-linear gate. Keep the installed CLI, explicit pin,
grain policy and fallback paths. No new encoder dependency in the app.

* The [SVT 4.0.0 public API](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.0.0/Source/API/EbSvtAv1Enc.h)
  specifies blocking low-delay packet retrieval. The
  [encoder guide](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.0.0/Docs/svt-av1_encoder_user_guide.md)
  describes preset and rate control requests. Exercise the actual ABI
  and inspect its output before trusting successful parameter submission.
* [Linux tmpfs](https://www.kernel.org/doc/html/latest/filesystems/tmpfs.html)
  can swap. Budget the shared pages and test release before reuse.
  Neither a small socket payload nor a successful mmap proves a speedup.
* The [BD metric study and references](https://github.com/FAU-LMS/bjontegaard/blob/main/README.md)
  motivate checking interpolation sensitivity on sparse curves. Compare
  shape-preserving cubic integration against the existing linear gate.
  A favourable interpolation alone must never qualify a preset.

**Hypothesis.** On cheap graphics with a costly native encoder, a single
pinned SVT start and import through two slots might save enough time for
10×. First kill that claim wherever non-encoder work alone exceeds 10%
of baseline wall. Challenge soundness by wrapping the slots immediately
after import, including at a key boundary, versus identical pictures
retained intact through drain. Fail on any decode divergence, silent
preset substitution, header change, missing release or excessive delay.
Reject a quality win that disappears under the second interpolant.

**Design.** Drive the real SDK through the wire with high-contrast Y/U/V,
verify independent decode and include a no-reuse control. Keep evidence
scoped to each pinned rung. Retain all earlier budgets and the 12-scene
census, including short titles and cards, fractional demo, moving
graphics, footage, heavy renders and UHD. Alpha, 10-bit and odd inputs
are refusal controls. Report lab checks separately from cold whole jobs.

## What failed and what changed

The implementation base advanced to 80ba2a56e before the first push.
It includes the software BD harness. The SVT gate now reuses its PCHIP
integrator rather than introducing a third metric implementation.

**Kill the pre-input header shortcut.** With the Linux x86-64
[conda-forge 4.0.0 SDK](https://api.anaconda.org/release/conda-forge/svt-av1/4.0.0)
(build hecca717_0), at 320×180, 30000/1001, 1500 kbps, key interval 8,
the provisional sequence OBU differed from the first real keyframe.
For example P4 changed the bytes following 3c fe cc from 02 f8 to ea f9.
EffectCraft checks exact in-band sequence equality. The original path
could open successfully and then fail on the first real packet.

Keep the same SVT1 wire and bounds. The reply now carries one complete
probe key packet, including any temporal delimiter. It comes from an
independent encoder with identical settings reading the initial zero-filled
slot before any real submission. Deinitialize that instance before opening
the actual stream. The Rust host removes the delimiter, requires a shown
key picture, derives av1C, and still checks every movie sequence header.
A legacy header-only sidecar declines at open. Rebuild and re-pin the
helper. The one child now pays two encoder initializations and one probe
encode. Neither test data nor rate history reaches the movie. If probing
fails, exceeds 4096 bytes or times out, use normal open refusal.

**Local observation.** GCC with -Wall -Wextra -Werror successfully built
the C sidecar against that SDK. At the above settings, P4, P6, P8 and
P10 passed the independent libdav1d comparison for 18 sentinel pictures
each (keys at 0, 8, 16). P10 also passed for three 3840×2160 pictures.
The two-slot build and one-slot-per-picture control decoded identically.
This covers ordered consumption, sample counts, sequence agreement,
geometry, keys, limited BT.709 signalling and Y/U/V placement. It
checks the library log for preset substitution. P10 carries an SDK
warning about possible artefacts. This dynamic SDK smoke test cannot
qualify an operator build or measure end-to-end speed. No SDK, codec,
third-party image or binary is packaged. The test generates original
flat Y/U/V values in memory.

For a trusted SDK, build the normal binary as before and build a second
copy with -DSVT_TEST_KEEP_SLOTS for the no-reuse control only. Run

```sh
python3 helpers/svt/check_wire.py /path/to/effectcraft-svt /path/to/control
```

The control is test-only and refuses more than 18 pictures. Use neither
a dynamic smoke-test pin nor the control executable as ship evidence.

## Qualification

Use the [same evidence format and thresholds](astra20-svt.md), with
proof.slot_reuse also required. Attest only after the candidate build
passes the retained-input comparison. Use the exact pinned selector from
the host receipt, and include both initializations in every wall and IPC
measurement. Each side needs at least four points **inside** each common
PSNR interval as well as at least half-span overlap. Sample more than
four rates to accommodate shifted endpoints. Both PCHIP and piecewise
linear log interpolation must pass. For each scene use the worse log
rate per plane and lowest log speed over planes and methods before
aggregating. Thresholds remain 1.5× geometric mean, 0.9× floor, +2%
mean and +5% worst per-plane rate and ≤10% UHD IPC cost. Independent
checks and source identity remain required.

| Regime | Cases | Whole-job result |
| --- | --- | --- |
| Short or cheap graphics | demo, title, cards | Unmeasured, probe cost exposed |
| Motion and detail | moving, grid, decoded footage | Unmeasured, check chroma and key seeks |
| Render dominated | fractal, three, mattes, mblur | Unmeasured, check exposed encoder fraction |
| Bandwidth limited | moving4k, cards4k | Unmeasured, three flat UHD frames are only a transport test |
| Ineligible | alpha, 10-bit, odd geometry | No speed credit, require decline or verified fallback |

**Verdict.** Hold every preset for shipment. A single-start 10× argument
is disproven for this implementation. A long encoder-bound win remains
untested. No corpus BD, RSS, durable publication or audio claim.

## Follow-up design after db712b126

The integrated serial encoder preserves shared picture allocations. Its
retained-surface route covers semiplanar device input only. The SVT sidecar
always reads slot i mod 2. A held title or alternating two-card pattern
can therefore use a slot already containing the required Y/U/V planes.
[Weak allocation identity](https://doc.rust-lang.org/std/sync/struct.Weak.html#method.ptr_eq)
compares allocations without keeping the image alive.
[Arc mutation rules](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.make_mut)
detach weak observers before in-place mutation can change the value.

Hypothesis: reduce raw host writes at least 10× on 20 or more consecutive
samples of A A A or A B A B with shared immutable planes. Prime two slots,
then require an exact match against the allocation submitted two ordinals
ago. A 30-frame 4K hold would write 24,883,200 instead of 373,248,000 bytes
to tmpfs. This is an analytic bound on host writes. SVT still imports
and encodes every picture, including all keys, with uninterrupted rate
history. No compressed replay or wire change.

Disprove by interleaving unshared submissions, replacing one plane, using
distinct equal allocations, releasing the source early, or withholding
credits across a wrap. Refuse stale generations. Compare stock and
retained-slot decodes, samples and counters on each rung, including a cut
at a key and an odd-length tail. Require the same independent BD and cold
wall gates. Expect little benefit for unique motion, footage and costly
effects. The alpha, odd and 10-bit controls stay outside this path.

## Sparse shared input after 6e16b0b4a

The serial MP4 path still uploads all three planes for a newly allocated
picture, even when the render window holds the previous occupant of the
same slot and only a few rows changed. The two-slot wire always selects
i mod 2. An immediately preceding frame in the opposite slot is unusable.

Hypothesis before code. While the exact i−2 allocation is still alive,
[upgrade its weak handle](https://doc.rust-lang.org/std/sync/struct.Weak.html#method.upgrade)
only for comparison. Drop that borrow before waiting for credit. Compare
whole byte blocks at both ends of each plane and send at most one
[positioned write](https://doc.rust-lang.org/std/os/unix/fs/trait.FileExt.html#method.write_all_at)
per plane for the unproven middle. Keep the existing constant-time identity
path. In a warmed UHD ring, motion confined to a 100-row band can remove
over 90% of upload bytes even if every frame has a new allocation. This
counts host writes only. Comparing the two inputs also spends bandwidth.

Disproof. Reconstruct every slot against full uploads with disjoint edits,
last-byte chroma changes and short final blocks. Forbid a patch across
missing identities, expired weak handles, stale releases, missing packet
credits, failed writes or rejected replies. Keep ordinary uploads on misses.
Kill the speed hypothesis if comparison costs as much as the saved writes,
the window does not keep the source alive, or independent decode changes.
No change to SVT1, packet history, quality settings or release semantics.

Implementation uses 4096-byte comparisons and reuses the existing import
and packet windows. A changed plane sends one span between verified ends.
A distinct equal allocation can therefore submit three empty spans after
a complete comparison. The original weak-identity repeat counter still
counts only identical allocations. The receipt reports bytes avoided by
patches separately and subtracts both savings from the input volume.
A provider that declines the patch gets a normal upload. Any failure once
a patch starts ends the job.

The independent wire experiment now also sends moving strips in all three
planes, resets both slots across a key, then compares the complete decoded
movies with and without sparse writes. Its bands are known by construction.
The Rust regression cases separately cover the block scanner, both lease
representations, geometry, cross-plane bounds, release and packet credit,
and write failure. All new cases are unexecuted.

## Static AV1 delivery hypothesis after 1fb7026f9

The fork now preflights a single CPU picture for some hardware adapters.
The current SVT lease and sparse uploads still import and encode every
tick. The libaom loop retains raw pictures and restarts on change. For
a verified static movie we can use the SVT ring itself as the comparison
source and close the codec after one group. A 600-frame title with 24
frames per key interval would encode 24 real pictures plus the existing
probe, instead of 600 plus the probe. That is an analytic 24× reduction
in encode calls including the probe. The cold wall target of 10× still
needs nearly all baseline time in encoding and a cheap render and mux.

The [AV1 specification](https://aomediacodec.github.io/av1-spec/) defines
a fresh coded sequence at a shown key. The [AV1 MP4 binding](https://aomediacodec.github.io/av1-isobmff/)
requires a sequence header before the first shown key in a sync sample.
Use only a complete closed low-delay group starting there. Preserve the
original key spacing, one sample per tick, timestamps and audio. No arbitrary
inter-packet substitution, show-existing rewrite or SDK change.

Challenge an explicit pinned P8 experiment with 2–600 frames, at least
two complete groups and no partial tail. Require a static CPU hint before
open. Independently prove final I420 equality by retained generation or
full plane comparison against immutable slot zero. Abort on any change,
bad release, sequence disagreement, missing EOS, cancellation, excess
group bytes or truncated movie. Recheck every emitted packet in the usual
export validator. Limit group payload to its requested bitrate budget
and 8 MiB. Repetition restarts rate history and may change quality.

Disprove on cold matched-quality wall and bytes vs ordinary P8 for long
titles, single cards, static heavy compositions and UHD. Seek each key,
compare independent decoded groups, verify fractional timestamps and audio.
Challenge late chroma pulses, unknown preflight, moving cards, demo, footage,
alpha, deep or odd outputs. Declines do not count as wins. Reject promotion
on any incorrect frame or if the existing rate and quality gates fail.

### Trying static delivery

For a Linux AV1 MP4 bitrate job, select
`--video-helper svt-shm-p8-hold@sha256:HEX=/opt/enc/effectcraft-svt`
with the full digest of the trusted SVT1 binary. Compare with
`svt-shm-p8` using the same pin. This changes the encoded stream.
Use strict footage with one unchanging composition, even dimensions
and limited-range Rec.709 I420. For
example, request 600 frames and key spacing 24. A successful run should
report 24 replayed groups (576 frames) in addition to the original group.
The startup hint scans at most 600 frames per candidate renderer.
Missing proof, partial groups and incompatible requests decline before
opening the whole-group helper. Normal adapter selection can then continue.

The host sends the original key interval as the SVT1 frame count and
checks the same probe and display geometry as P8. It reads fresh input
against the first slot in small chunks. Once both slots contain the same
verified picture they stay unchanged. A retained lease or three completely
compared empty spans also prove equality at exactly i−2. A nonempty
patch requests a full comparison. During the first group the existing
release and packet credits apply. Only after successful exit may the host
replay. The exporter validates all output, including the replay count and
each repeated header. After input begins, a mismatch, a failed drain or
an over-budget group fails the staged export. There is no midstream
switch. The rate cap is a group average on MP4 video payload. It cannot
establish quality, peak bitrate or decoder buffer behavior.

The Rust socket cases use native AV1 samples with delayed delivery,
fractional timestamps, fresh decoder seeks, missing drain receipt,
insufficient budget, stale generation and a last-byte chroma change.
The independent SVT wire exercise compares concatenated closed groups
with separate libdav1d decodes. Both are source additions only. Actual
SVT output, end-to-end wall, playback, audio sync and BD remain unmeasured.

### Short or uneven static cards

Select `--video-helper svt-shm-p8-card@sha256:HEX=/opt/enc/effectcraft-svt`
for 4–600 frames at key spacing of at least two. This opt-in uses the same
pinned SVT1 binary. It can insert more keys and reset rate history more
often, so compare quality and size with ordinary P8. It caps the group at
24 pictures, the requested maximum spacing and half the movie length,
whichever is shortest. It prefers the largest divisor above half that cap.
Without one, it uses the cap and takes a prefix of the drained group for
the last few displayed pictures. An 11-frame card at automatic spacing
and 30 fps uses two groups of five and a final key. A 599-frame card
uses a seed of 24, 23 complete replays and 23 prefix frames. Counting
the startup probe, that second case models 25 encoder inputs versus 600.

The payload check counts the actual repeated prefix, including the extra
key. A seed can fit its budget and still fail this second check. A failure
after submission aborts the staged file. Check the reported interval,
complete replays and prefix length against the sync table. Seek every
group, especially a one-picture tail. The independent wire exercise
compares the last group with a cold decoder and the original seed.

Both static recipes open before the automatic compositor timing probe.
For a settled renderer, check all progressive samples with that renderer.
Short undecided jobs use the GPU candidate selected by the ordinary
under-12-frame rule. Longer undecided jobs must pass separately on both
possible winners. No preflight commits the choice or skips frame logging.
The host verifies final packed planes regardless of renderer. Nested
compositions still need valid picture keys through their dependencies.
A 16- or 32-bpc project may deliver 8-bit output. True 10-bit output,
alpha, odd dimensions and unverified footage remain outside this recipe.

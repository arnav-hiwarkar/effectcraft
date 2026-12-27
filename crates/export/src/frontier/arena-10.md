# Arena 10. Whole-movie quality under a deadline

**Hypothesis.** When delivery cannot fit, choosing the greatest predicted
reduction in loss per unit of remaining work can yield an earlier useful
movie than caller order. When delivery fits, go straight to delivery.
All speed, quality and availability effects are unmeasured.

**Finding.** At 0b0298e95 the ordered frontier stops at the first estimate
that does not fit. With ten seconds left, a four-second preview can also
displace an eight-second delivery. The shot allocator prices additive serial
video work. Mixing settings from two passes can produce a combination no
continuous writer offers. Even one damaged caption can disappear into the
sum. Finishing frame progress can precede opening the movie writer.

**Scope.** Native opt-in only. Keep the existing ordered API. Compare
explicit complete compression variants of a single immutable render.
Require full shot coverage and reject previews on protected or unknown
content. Use one realizable choice per shot for each pass. Budget the
entire rerender, including non-video work and uncertainty. Reprice remaining
candidates after each receipt. Publish only through the existing continuous
writer, private staging and fresh-name link. Keep every successful receipt,
including a late link, and count only timely delivery as fulfillment.

**Falsifier and later kill test.** Pair direct, ordered and ranked runs
across the 15 evidence scenes, tight budgets around each pass cost and
fractional-rate audio. Include a singleton title, nested text, one bad shot,
expired predictions, an over-cap group, delayed drain, slow link, name races,
full disk and stops at final progress. Independently decode and seek every
receipt through EOF against its own continuous export. Compare timestamps,
audio trim, field order, dimensions, colour, alpha and protected crops.
Reject one invalid handoff, overwrite, lost receipt, protected regression,
dominated rerender, stale admission or concealed miss. Record first usable
time, delivery misses, prediction errors, wall time, bytes and peak RSS.
Drop if availability does not improve at the agreed quality floor or if
delivery misses increase versus direct export.

**Proof gaps.** INCORRECT to infer playable output from frame counts or
quality from preset names. INSUFFICIENT evidence for calibrated predictions,
semantic labels or a hard deadline. The earlier repeat study in
EXPORT-EVIDENCE.md had changed reconstructions in seven edit classes.
No speed or quality result transfers here. NOT DONE builds, playback,
fault injection, G1–G6, queue integration and measurements. Blocking work
can overrun the budget. A false caller classification or inaccurate model
can choose a worse preview. Keep directories and external inputs stable.

### Rejecting duplicate audited upgrades

A new target bitrate can still produce the same movie. For ranked upgrades
only, compare the actual decoder configuration, ordered sample sizes, edited
PTS values and every payload byte with the last fully decoded preview in this
request. The immutable reference pictures, shot layout and single-threaded
decoder settings are shared for that request. Whole-stream equality can only
reject an upgrade because no shot could strictly improve.

Check the new track, edits, timing and payload limits first. For the leading
samples with matching sizes and presentation times, compare and replace
the private bytes in place. A changed
last byte still requires a fresh decoder from sample zero through flush.
An identical prefix can save the reference scans for whole shots returned
before the first changed decoder call. Verify the return count on every
matching call, picture metadata and complete planes. Carry forward the
previous loss and each picture's Y, Cb and Cr peaks against the same limits.
Always charge the new sample sizes. Recompare the entire shot if any part
is still delayed. Flush, later IDRs and matching suffixes grant no credit.
Stream from the first size or timestamp mismatch and use the ordinary
streaming path without a recording. A large tail stops further retention
at the first sample that does not fit. Only a match covering every sample
can trigger the duplicate veto.
Do not reopen any published file. A failed comparison, audit or publication
ends the run before another candidate can read incomplete history.

The recording uses at most 4 MiB of otherwise unused reference allowance
under the common memory accountant. Declined retention leaves full decode
in place. Charge all candidate forecasts for full decode. Copying and
comparing inputs may cost more than they save. No timings or corpus results.

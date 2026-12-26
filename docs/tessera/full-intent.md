# Hardware input and rate intent

The old HEVC trial spent about one fifth or less of the comparison bytes. That observation does not establish equivalent quality. The hypothesis is that a depth-aware, cadence-aware budget can avoid accidental underspend. All new settings and performance are unmeasured.

Use the project codec quality field only for HEVC quality mode. H.264 has a bitrate and preset. A JPEG or WebM slider cannot set its rate. Keep the requested average for bitrate mode. A VT v1 point can request either a quality point or average, plus a peak. Requiring both as session controls would misrepresent this protocol. Bind an exact byte target and frame count to each automatic trial, independently count output samples and refuse publication if outside the existing five percent guard. Short clips, static titles and noise can miss badly. An operator calibration takes precedence over heuristics. Do not substitute a table entry from another depth, frame count or intent. Decline unsupported policy before submission. Once input starts, errors abort staging.

Negotiate progressive limited-range Rec. 709. Match HEVC headers to Main or Main10, charge both shared slots at the negotiated sample width, and retain deep source precision through planar submission. P010 is a provider packing choice. CPU mapped exchange still copies.

Reject later on any decoded colour, depth, timestamps, conformance, stale reuse or quality regression at comparable bytes. Compare the same build across at least ten scene classes with cold and repeated exports, few and many cores, per-class ratios, geometric mean, worst class and separate peak memory. No claim of quality matching follows from byte count.

## Activation

For an explicit trial use `--video-helper vt-intent=/absolute/path` with
`--format hevc --profile main10 --rate-control quality --video-quality 70`.
An equivalent `-intent` selector exists for nvenc, amf, qsv and vaapi.
Plain providers retain their original bitrate behavior. The raw VT permille
flag is a separate diagnostic without this automatic byte guard. An exact
`vt-rate-v1` table may bind `project_quality` to a VT point if it also
includes a peak, exact frame count and reference byte count.

At quality anchors 1, 40, 70, 90 and 100 the initial HEVC Main budgets are
18, 54, 125, 280 and 550 millibits per pixel per frame, with VT points
280, 560, 780, 914 and 990 per thousand. Main10 uses 22, 65, 150, 336
and 660, with points 300, 580, 800, 930 and 995. Interpolate between
anchors, multiply by coded pixels and rational frames per second, round
up to kbps, floor at 50 and decline above 500000. H.264 High preserves
explicit bitrate. The VT peak is twice the H.264 average or 2.5 times
the HEVC budget. These are initial hypotheses, without visual calibration.

VT verifies the prepared rate receipt and actual sample totals. The other
providers receive an average request and the host counts their video bytes
through drain. Their API does not establish driver-side rate readback, CQP,
strict CBR, native CRF or ROI. An explicit average translation can reject
even a visually excellent static clip. Use a measured reference table where
available. No estimate is evidence of equivalence to software.

For the separate [fixed HEVC luma QP trial](astra20-cqp-roi.md), the host
checks emitted slice QPs before and during export. Native driver controls
remain unverified.

The Linux provider returns the profile, depth, adapter, preroll and requested
rate in its open reply. Require that receipt for translated average jobs,
including the matching one-second buffer and provider VBR or CBR relation.
Bind it to this job only. An old helper omitting it can still take ordinary
bitrate work. Refuse a translation before submission when the declaration
is incomplete. This cannot independently verify a vendor driver.

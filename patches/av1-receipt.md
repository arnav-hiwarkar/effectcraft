# External software AV1 for MP4 • protocol experiment, unmeasured

The MP4 writer in this base requests a sample entry before the first packet.
Hello only advertises names. Waiting for a sequence header in packet zero is
too late. Also, a helper can release each slot after copying input and never
send output. A 4–8 slot ring alone leaves pending PTS storage unbounded.

## Hypothesis and stop criteria

Require the chosen software backend to accept the exact request and supply a
restricted av1C record before giving it any input. Limit reservations plus
submitted pictures awaiting output independently of slot returns. With one
ordered temporal unit per input, checking both timestamps on a zero-based
grid replaces the set of pending timestamps with constant space.

Stop on a changed backend or setting, missing or inconsistent record, delay
that needs more input than the window permits, a timestamp gap, duplicate,
reordering or incomplete drain. Preserve the destination on failure after
submission. No automatic backend selection or restart.

Historical fork AV1 fast rows give median wall / render-busy seconds of
6.83 / 0.34 for title (732e362ea), 4.44 / 0.48 for cards (050e0aa7d),
34.37 / 8.84 for demo (1c121ad44), 4.99 / 1.76 for moving (d4637fe26),
22.06 / 8.09 for movinglong (b1d1baae4) and 5.66 / 2.89 for moving4k
(973f43e0f). Even a free encoder with unchanged render time gives a 4.71×
geometric mean ceiling and 1.96× worst case. Title alone leaves 343 ms
beyond rendering at 10×. These observations predate this branch and the
workloads overlap. A different encoder could change CPU contention.

Abandon the 10× route if a paired same-head null path with transport, audio,
mux and publication misses it. Hold any smaller backend until real exports
show ≥3× geometric mean, no slowdown per scene and BD-rate ≤0% per scene
with at least four overlapping points on each curve. Require the full corpus,
independent decode, seek and audio checks, failure preservation and process-tree
memory measurement. Exclude fallback from wins. No helper or codec ran here.

## Protocol v2 scope

The public MP4 request requires a specific software backend, progressive RGB,
8-bit limited-range 4:2:0, Rec.709 and target bitrate. A plan naming another
backend is refused even when both names were advertised. Native exports,
WebM, packet reuse, parallel GOPs and hardware are outside this experiment.
The separate format planner still describes wider capabilities.

Open declares 4–8 slots. Opened must echo the backend and configuration,
supply its backend version, resolve an automatic level and declare delay D
strictly below the slot count. This subset accepts only the four-byte av1C
header with Main profile and tier, matching level, 8-bit 4:2:0, unknown chroma
position and no presentation-delay field. Extra config OBUs are refused.
A future adapter must validate the in-band sequence header, level suitability,
displayed temporal units and actual keyframes against the receipt. Metadata
alone cannot establish any of them.

Each reservation consumes one of D + 1 credits until its packet arrives.
A Frame echo returns only its slot. At most D later pictures can be needed
for progress. The host must keep draining replies while backpressured and
flush a short final window. Opening budgets 256 MiB for the ring, one
private raw copy per slot and a single maximum packet. This is a proposed
admission limit, with no enforcement of child allocations, codec references
or transport queues. A real host still needs deadlines, cancellation, reaping,
staged publication and a separate memory budget for those costs.

PTS and DTS both equal the checked zero-based index times fps_den in units
of 1/fps_num. The session checks the first key flag, maximum key interval,
one packet per submitted picture and all echoes before close. The default
failure action preserves the destination. Explicit permission can allow
compatible in-house fallback only before submission. Cancellation is terminal.

The test source exercises framing and truncation, incompatible outputs and
receipts, early slot returns, fractional timestamps, missing or duplicate
output, invalid first packets and drain. No build, checks, tests or timing
runs were performed for this change.

# Rolling closed GOPs on the export workers

## Hypothesis and scope

Unmeasured. With a short first render sample, a changing frame cap or pressure on packet storage, some GOPs start late. Letting an idle encoder begin its next independent group as soon as its previous one has drained could reduce the number of render and encode passes. Compare against the existing parallel scheduler with the same workers. Fully occupied passes have little to gain.

At b8ec419e2, `Gops::batch` takes the suffix of the encoder array starting at the next mux picture. Earlier encoders sit out that pass. The MP4 writer already limits each fresh run at replay boundaries including `fresh_end`. Cache trimming assumes round-robin whole groups. Preserve that mapping, the contiguous Auto sample, the original mux and audio windows, and the short final group. Never request a picture beyond this run.

## Objection and proposed guardrails

A slow head can be locked out by later completions. Reserve its output slot first, send its packet straight to the caller's batch and never wait for lookahead space. Use the existing Rayon workers and a bounded ring of future groups. Hold nonblocking mux credits for speculative packet storage through dequeue or discard. A watermark alone permits a whole pass of overshoot. Reject excess retained output and continue on the current head encoder if a speculative encoder advanced too far to keep its result. Never silently retry a codec error. Discard queued work on cancellation or failure.

A key flag cannot prove reference closure or rate independence. Restrict the experiment to the existing immediate-output software paths with fixed closed intervals and constant quality. Keep global bitrate, unknown codecs, continuous helpers, movie decoding and deferred rendering out. Do not infer new splice points or change the key interval. Native opt-in via `EFFECTCRAFT_GOP_SHARDS=1`.

## Risks and later kill criteria

The bound applies to retained speculative packets. Codec scratch, packets being produced by the active pass and the caller's mux batch need separate accounting. Re-encoding abandoned prefixes can cost more than waiting. Test tiny and huge packets, scarce or exhausted credits, two competing exports, a suspended render, cancellation on drain, a slow first encoder and a late worker error. Reject any stall, leaked reservation, hidden error, extra progress, missing or duplicated picture, crossing of a replay boundary, or retention above the declared limit.

Measure wall time, peak retained bytes, pass count and worker occupancy for short clips, long uneven scenes, repeated frames, alpha and deep colour. Compare forced serial, existing parallel and rolling schedules. Reject the speed hypothesis without improvement on uneven workloads or with over 5% short-clip overhead. Reject any seam decode or seek failure in Chrome, VLC or QuickTime, timestamp or audio drift, or over 2% BD-rate loss against continuous encoding at equal quality. No build, test, playback or performance result is claimed.

## Implemented limits

The experiment uses at most the existing 16 lanes, one picture per lane per pass, further limited by the current CPU cap. Each lane can queue at most 256 pictures and no more than one group. Ahead slots reserve four bytes per pixel plus 64 KiB apiece from the 64 MiB GOP watermark and the native mux credits. Successful packets shrink that reservation to reported capacity plus the receipt. The credit ends at handoff to the existing mux batch. The caller's batch, spare queue allocation and transient encoder output are outside that retained-packet limit.

A refused reservation shortens the pass without touching the unassigned encoders. If actual capacity exceeds a reservation, discard all speculative results and continue this fresh run serially from the current head. Remember previously credited prefixes to avoid counting them twice. The encoder adapter remains responsible for closed references, compatible configuration and immediate output. This scheduler does not certify arbitrary bitstreams or enable external helpers.

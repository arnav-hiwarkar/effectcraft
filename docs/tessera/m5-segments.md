# Ordered dispatch for closed software GOPs

## Hypothesis and finding

A slow picture at the mux head can leave other encoders idle despite room for
more packets. At 017edb326 the native shard path maps a group to its index
modulo the worker count. Each pass joins all workers after one picture and a
worker cannot start another group until its queue drains. A full early queue
also stops the search for work. Decoupling ownership of unfinished groups from
ordered delivery of finished packets could help uneven scenes. This prediction
is unmeasured.

## Counterexamples and design

A closed group may still carry bitrate debt. Keep the existing constant-quality,
aligned, independent software paths and the movie, deferred and external
encoder exclusions. Keep the initial contiguous Auto sample and the caller's
fresh run, audio windows and replay boundaries. Do not infer a splice from
a scene change or key flag. A worker owns each group until the last picture,
including over a batch boundary. Only then can it claim another group, even
if its old packets still await delivery. Commit by absolute frame index.

Reserve the head's place in the caller batch without a speculative credit.
While its encode runs, let other workers advance in bounded rounds. A pending
render must yield back to the caller after scoped work joins. No lock spans
render or progress. An enormous speculative packet cannot be put back into its
advanced encoder. Discard speculation, continue only on the intact head and
remember exact credited pictures, since one queue may now have gaps. A worker
error, panic, cancellation or dropped future must retire all reservations and
invalidate the stream.

## Bounds and risk

Keep the native shard opt-in, at most 16 encoders, the live CPU picture cap,
256 retained receipts per encoder, the 64 MiB queued packet limit and one
nonblocking mux permit per speculative picture. Reserve four bytes per pixel
plus 64 KiB before rendering and shrink to reported capacity plus receipt.
The caller batch, codec working memory, transient packets and unused deque
capacity are separate. Limit extra rounds behind one head to bound cancellation
latency. A slow non-head worker can still delay its round. Assignment can
change HEVC cache locality. Cache trimming is an optimization only.

## Kill criteria for later validation

Compare the same render and encoder settings on short, uneven and steady
clips with a delayed head, long groups, alpha and high bit depth. Reject the
hypothesis without a wall-time win on skewed work or with over 5% overhead on
short clips. Reject lost or repeated progress, packets or timestamps, increased
rate debt, over 2% BD-rate penalty, header mismatches, failed decode or seeking
across any seam or short tail, stale replay or audio drift. Exercise one slot,
an oversized packet after disjoint prefixes, nested exports, cancellation and
suspended futures. Reject any stall, leaked credit or budget overrun. Source
and regression cases only, no execution or performance claim.

## Integration

The existing native `EFFECTCRAFT_GOP_SHARDS=1` branch in `Gops::batch` uses
this dispatcher for eligible MP4 and WebM runs. The default scheduler is
unchanged. Dispatch the due picture on a scoped Rayon worker and poll the
other encoders on the caller. Refill for at most four rounds total per head,
also capped by the remaining batch length. A round joins its speculative
encoders together. Once a refill render yields, the head joins before control
returns to the executor. The same render future resumes on wake. No extra
pool, thread, resident service or replay format is required.

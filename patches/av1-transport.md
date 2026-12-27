# Software AV1 host transport • protocol v2, unmeasured

The native Rust entry point is `effectcraft_host::av1_transport::run`. It takes an
explicit `Mp4Request`, slot count, cancellation flag, fallible iterator of owned
(PTS, Frame420) pictures and a fallible consumer. No normal export, CLI, hardware
helper, WebM, packet cache or parallel GOP path selects it. There is no codec
implementation, packaged program, implicit fallback or output file in this change.

## Hypothesis and limits

A bounded file exchange can move pixels without enlarging the v2 control
protocol. This allows a separate measurement of the costs of crossing the
process boundary. Historical fork results cited in av1-receipt.md give a
4.71× render-only ceiling across six scenes at unchanged render cost, worst
1.96×. Even title leaves 343 ms beyond rendering for a 10× export. The
previous ten-frame CPU screen measured 1049 ms/frame for native bitrate,
295 for SVT P10 and 442 for libaom Good 8, with respective external quality
losses of 4.91 and 7.79 dB. These different workloads and settings cannot
predict current export speed or matched quality.

At 3840×2160 the input alone is 12,441,600 bytes per frame, 373 MB/s at
30 fps before copies. Four slots occupy 47.46 MiB. Admission reserves space
in the model for the ring, a private copy per slot and a single maximum
64 MiB packet within 256 MiB. The file length is set before spawn. Physical
storage may still fail on write. A pending caller frame, retained callback
data, pipe buffers, thread stacks and child internals need separate accounting.
The host cannot enforce the child's private allocation or lookahead.

## Packet progress before another input pull

At `457d853f9` the explicit v2 worker asks for another picture before
checking credit. With delay one, it pulls picture three before delivering
packet one. A producer that needs that delivery to recycle capacity can
block inside the iterator, outside the pipe timeout. The Linux software
adapter calls `effectcraft_software::encode_pictures` directly and does
not speak v2.

The hypothesis is that after D + 1 outstanding submissions, delivering
the due packet before calling the iterator breaks this wait cycle. A slot
echo alone must not trigger another pull. Disprove it if a helper error
following that echo still lets the producer start another picture, or if
a shorter stream needs another input to reach Flush. Do not wait for a
slot just to discover EOF. This ordering can reduce render/encode overlap,
especially at zero delay. No throughput or memory benefit is measured.

## Contract for a future provider

1. Install a trusted executable at `helpers/effectcraft-av1-encoder` beside the
   running executable, with the platform executable suffix. This dedicated
   name avoids ordinary effect scanning. The host rejects symlinks at the
   helper directory and executable, uses no shell, clears the environment
   and passes exactly `--effectcraft-av1-v2` and the exchange path. The
   installation directory must be trusted. There is no sandbox or signature
   verification. Run as a single child without passing pipes to descendants.
2. Read binary v2 on stdin and write only v2 on stdout. Stderr is discarded.
   Send Hello first. The host matches only the requested SVT-AV1 or libaom
   advertisement, even when both appear. Follow encoder_helper/wire.rs and
   av1-receipt.md. Open the exchange read-only with an independent cursor
   before Opened. The host unlinks it on Unix after acceptance. Send Error
   for an unsupported request. A positive receipt must declare the actual
   backend version, effective settings, av1C and delay D below the slot count.
3. The caller accepts Opened before the first iterator pull. Each Frame names
   an offset of slot × slot_bytes. Read tight Y/U/V, 8-bit limited Rec.709,
   ceil-divided chroma. Echo Frame only after releasing those bytes. The
   host validates each plane and writes the entire reservation before sending
   its descriptor. Each echo frees a slot. Each packet restores a separate
   picture credit. With D + 1 pending pictures the helper must emit the
   oldest packet without waiting for another Frame or Flush. The host waits
   for consumer acceptance before pulling more input. Only small controls
   use stdin. A new picture may still need to wait for a free slot.
4. Return one ordered temporal unit per input on the exact frame grid. The
   host waits for consumer acknowledgement before reading another packet.
   At iterator end it sends Flush even for a short window. Echo Flush after
   all packets and slots. The host sends Close, closes stdin and requires
   empty remaining stdout, EOF and successful child exit. Missing helpers,
   malformed replies, cancellation, I/O and consumer errors fail the stream.
5. A worker handles blocking pipes and frame I/O. Each wait for a worker
   event or child exit has a 30 s deadline with cancellation polling. Caller
   callbacks, spawn and OS kill/reap are synchronous. Errors drop the direct
   child guard, which kills and waits if still running. After an error the
   host allows 250 ms for worker shutdown before detaching a stuck worker.
   An inherited pipe or stalled filesystem could retain resources after that.

## Evidence still required

The tests use synthetic message transcripts and marker bytes to exercise
transport and refusal. A separate test uses the test binary as a blocked
child for cancellation. No checks, tests, helper or measurements ran here.
The consumer receives provisional data. Before publication independently
validate AV1 syntax, sequence and color, actual keyframes, random access,
display order, decode and audio alignment. Stage all output and preserve the
prior file on failure. Require separate provider and distribution review.

Stop the 10× route if a same-head paired whole-export null path misses it.
Require real full-corpus ≥3× geometric mean with no scene below 1× and
per-scene BD-rate ≤0% across at least four overlapping points on each
curve, plus fault tests, G1–G6 and concurrent process-tree memory. Exclude
fallback. Hold promotion.

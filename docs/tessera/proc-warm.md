# Reusing the CLI process for a bounded export batch

## Hypothesis and source finding

Repeated short exports may amortize executable startup and initialization of
process-wide thread pools. At `b8ec419e2` the CLI already wakes when a render
finishes. Its single-output path creates a wired session, installs any video
adapter selected on the command line, opens the project, unqueues old items
and checks final queue status. Reuse that path per job. Keep GPU devices,
project graphs, helper clients, cancellation and render state job-local.
All performance, memory and correctness results are unmeasured.

## Objection and experiment

A matching package version cannot identify a build. A fresh session can still
see global state. In particular the font database keeps old faces even after
a rescan. Launch the same image over inherited anonymous pipes, match protocol,
image identity and job inputs before dispatch, and retire a worker that scanned
system fonts. Exclude external effect helpers whose registry spans sessions.
Only the original operator command line may select a video adapter. No command
or path comes from a pipe request. Keep one outstanding job and stop on the
first failure. Lost acknowledgement can follow publication, so never retry it.

On native Unix, try the development path with

```sh
effectcraft-cli render --warm-batch --json a.ecproj --out a.mp4 --next b.ecproj --out b.mp4
```

Each group is a strict, single-output render with its own project or explicit
`--demo`. No saved queue, scripts, templates, bridge, persistent disk cache,
missing-input exceptions or agent access. Ordinary one-shot render remains
available. A batch is sequential and earlier completed files remain published
on failure. Keep the installation and inputs stable during each export.
This experiment does not cache a render plan or infer a hit from a file name.

## Later rejection criteria

Compare 1, 2, 8 and 32 short jobs against separate CLI launches, including
startup, drain and worker exit. Record median and p95 wall time, worker count,
peak RSS, live descriptors and child count. Drop reuse if median total time
does not improve on repeated short jobs or RSS or descriptor counts grow
without bound. Include a long export and jobs that force retirement.

Alternate projects with equal IDs, replace footage in place, change a font,
mix adapters and CPU/GPU, delete an input and try to target a source. Compare
decoded frames, audio, timestamps, progress and destination replacement with
cold runs. Inject oversized and truncated messages, obsolete builds, repeated
IDs, a stalled handshake, parent loss, child crash and failure after drain.
Reject any stale output, access difference, wrong receipt, replay, stuck exit
or surviving worker. A killed process may leave staging files. A hard deadline
can interrupt a legitimate slow export. No throughput or isolation claim yet.

## Bounds and receipts

Use at most 32 groups and 64 KiB of arguments after the optional batch
`--json`. The last queued item must be the sole request and have one output
and at most 4,096 frames. The protocol checks the package, protocol version,
executable file identity, starting index and command-line checksum. Linux
executes `/proc/self/exe`. Other Unix systems require a trusted, unchanged
installation at the current executable path. The checksum detects accidental
disagreement. The private pipe and the fixed command line control admission.

Each message is at most 256 KiB, with a 15-second idle deadline and a
30-minute reply deadline per export. Closing the parent pipe requests
cancellation in the render loop. On failure the parent allows 15 seconds
for exit before forced termination. The JSON report lists acknowledged
jobs in order with worker PID and normal render result. An error makes the
batch fail even if a previous job succeeded. If output publication preceded
a lost or oversized reply, inspect the destination before a manual retry.

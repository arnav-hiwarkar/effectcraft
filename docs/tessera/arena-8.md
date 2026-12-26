# Arena 8 • Reuse a completed CPU blur across queue runs

## Finding and hypothesis

At `0b0298e95`, the local queue shares layer caches within a run and drops them between runs. A second strict render of an unchanged, generated still could avoid one source build and box blur. The writer, compositing, conversion and encoding still run. Speed and memory impact are unmeasured.

**INCORRECT** to promote viewer pixels or to trust a matching layer key. Both independent reviews identify a same-path, same-size, same-mtime replacement that can evade the viewer cache and hide a strict read failure. Display quantization is irreversible. GPU retries and disk hits also lack a successful CPU producer receipt. The earlier Neon census at `349435695` counted candidates only. Its producer hooks are absent here. The historical matched two-blur example had two hits and the default proxy policies had zero. The 36.947× unchanged figure in [export evidence](../../EXPORT-EVIDENCE.md) includes encoded history and seven edited scenes changed reconstructions. Neither establishes a preview gain.

**BROKEN** as a proof of reuse, a frame number or revision cannot identify the sample, output or dependencies. A live viewer LRU cannot establish ownership. Use only the queue's own completed CPU work in a separate session slot. Preview handoff, compressed sequence replay and packet reuse are **NOT DONE** in this lane.

## Experiment

Set `EFFECTCRAFT_QUEUE_BLUR_REUSE=1` for the native local queue. Queue one full-resolution progressive PNG or Targa picture of one 2D solid with one built-in Fast Box Blur. Keep the accelerator and disk cache detached. Requeue that same item unchanged in the same open project. Use a fresh queue cache on each run. Require a complete strict CPU export, an empty complete read set, the exact immutable composition, source values, project and render settings, module and destination. Transfer at most one immutable float buffer up to 64 MiB within the normal single-entry and shared memory limits. Eviction or refusal leaves ordinary rendering in charge. Do not open preview files, read back a delivery or change publication, cancellation, progress or overwrite decisions.

## Kill test for later

Compare disabled, cold enabled, then requeued enabled. Require a real CPU layer miss turning into a hit with identical float bits, packed bytes, independently decoded output and metadata. Change just the solid colour without replacing the composition. Require a cold draw matching the freshly edited reference. Repeat for blur radius, tick, proxy, guides, colour depth, alpha, output path, closed project, second session and memory pressure. Exercise same-stamp replacement, missing media, GPU fallback, fields, skip, Stop, full disk and failed writes. Any stale hit, changed error, damaged previous destination, retained partial work or unbounded memory kills the path.

**INSUFFICIENT** evidence for G1–G6, representative overlap or a performance claim. Count incremental hits over all processed demands and over baseline misses including zero-overlap sessions. Kill promotion below 20% typical demand coverage or without a net wall gain. Measure five counterbalanced pairs per scene across all 15 scenes on the same runner with exact head and patch provenance. Report end-to-end and combined producer/consumer wall, peak RSS, bytes, geometric mean and worst regression. Retention can displace more useful cache entries. A one-picture win cannot establish a movie gain.

## Implemented boundary

The opt-in runs in the local session dispatch, including a blocking queue run. Each eligible run consumes the previous slot once. Only one unsplit output with errors-only logging, no post-render action, skip, quota provider or overflow folders qualifies. Use current depth and switch overrides, Best quality, no crop or resize and no linear blending. The project must contain one composition, no proxies or footage, and at most 256 items. The solid must use static controls, no masks, styles, matte, parent, expressions or motion blur. Admission inspects at most 64 property nodes through two levels of subgroups.

The open-project flag, exporter and copy-on-write composition have weak allocation identities. Queue status updates can leave the composition intact. A source solid lives outside that allocation, so its size, aspect and colour bits are compared separately. The proof also compares project settings, queue item and source IDs, nested switches, complete render settings, complete module including template, resolved path and final layer key. Metadata strings retained by the proof are capped at 4096 bytes each.

The producer must finish normally with matching first file, dimensions and timing, one CPU cache demand and one resident entry. The session keeps only its float buffer with an empty read set in a separate holder registered with the memory accountant. Capacity counts against the cap. Clearing the session cache or shrinking its budget releases the slot. The consumer imports into a fresh CPU cache with derived byte views disabled for that draw. The normal compositor must still request the matching key. The info log distinguishes seeding from a hit and reports misses and admitted bytes. Admission does not guarantee continued residency.

The regression case uses the real queue loop and CPU compositor with an in-memory test exporter. It compares float bits and cache counts, changes module quality without changing the layer key, changes the source colour outside the composition, and injects failure after drawing. Compilation, test execution, production writer parity and measurements remain outstanding under the source-only brief.

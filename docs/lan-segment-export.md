# Experimental two-machine PNG export

Use two trusted machines with the same EffectCraft build. The operator supplies a private, authenticated, encrypted LAN share with exclusive directory creation and atomic rename. Only those two machines should have access. The CLI cannot determine where a mount sends data. Keep the output on the host, outside the share.

**The entire input file, including its metadata, is copied to the share.** The digest identifies the job. Anyone with write access to the share can impersonate the worker. Use only projects and peers you trust. There is no discovery, listener, automatic join or change to ordinary export.

## Render repeated pictures once

For one machine, use the compact command. It needs no LAN share or pairing.

```sh
effectcraft-cli farm-compact cards.ecproj --comp 7 --out ./compact --json
```

Both compact and hosted export group frames with the same renderer picture key, even across intervening changes. Every frame without a key gets its own slot. Each finished picture supplies all its output positions from the same PNG buffer. Files have independent contents. Disk writes still scale with frame count.

The report gives the number of slots in `plannedPictures` and the number of additional timeline positions in `groupedFrames`. These describe the plan. Actual render calls also include peer probes, samples, retries and any work overtaken by the host. Dense scenes can pay the planning cost without saving any draws.

## Run one paired job

On the host, choose a fresh job directory and a fresh output directory. Their parents must exist. Replace 7 with the numeric composition ID.

```sh
effectcraft-cli farm-host /mnt/studio/run-1 cards.ecproj --comp 7 --out ./paired --json
```

The host prints a SHA-256 digest to stderr and starts rendering immediately. Send that digest through a trusted channel separate from the share. On the worker, point to the same job directory and substitute the full digest.

```sh
effectcraft-cli farm-worker /mnt/studio/run-1 DIGEST --json
```

Short jobs may finish before a worker joins. Only the host reports completed output. Look for `complete.json` beside the zero-based `frame-000000.png` sequence. Ignore directories without that marker. After both commands exit, remove the job directory when you no longer need it. It retains the project, receipts and potentially late or unused payloads. Use fresh directories for another attempt.

## Scope and recovery

- One classic 8-bit composition with shapes, solids and nulls. The input limit is 16 MiB, 4096 frames and 8,294,400 pixels per frame. Text, footage, proxies, nesting, effects, expressions and projects requiring repairs are excluded.
- The host assembles full-resolution straight-alpha CPU PNG frames at the composition rate. This path has no movie muxing, audio, GPU or codec helper.
- The worker checks the pinned manifest, protocol, package version and project digest before parsing the project. It independently groups the pictures and checks the SHA-256 of the full slot-to-output mapping against the manifest before claiming the job. Both machines render frame zero. Matching PNG hashes admit the worker. Their probe durations set the share of remaining picture slots, capped at 24 per lease.
- The host works forward while the worker works backward. For each segment the host independently renders its highest numbered picture slot and checks the worker's digest. For the remaining slots the host verifies the job, segment, index and SHA-256 of the exact bytes it publishes. Sampling can miss differences on other frames. Package version equality alone cannot establish identical builds.
- Each verified receipt renews a 30-second progress deadline within a 180-second lease limit. A mismatch, read error or expiry retires the worker. The host renders all uncommitted pictures locally and ignores late results. The host can catch up and finish locally before the deadline. These deadlines cannot interrupt an operating system call blocked on a hung mount. Configure timeouts on the mount.
- `workerFrames` and `workerPngBytes` count accepted remote payloads. `segmentSamples` counts host-rendered references verified by the worker. A null `workerProbeUs` means the host never admitted a peer. A non-null `fallback` explains why the host retired one. Zero accepted payloads provides no evidence of distributed throughput.

## Compare against the serial path

```sh
effectcraft-cli farm-local cards.ecproj --comp 7 --out ./serial --json
```

The serial reference renders every timeline frame independently. Compare the ordered `pngSha256` arrays, dimensions, frame counts and rational frame rates. Rehash the files on disk to independently verify publication. Measure total process wall time through exit, including launch and manual pairing. The internal `elapsedMs` ends before manifest publication and shutdown. Record serial, compact and paired runs separately, including cases with no accepted work, a disconnected peer and a slow mount. No speedup is established by the protocol alone.

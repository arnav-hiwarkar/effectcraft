# Reusing video across queue deliveries

Base `ea8ddfaf479aa3e3458762c6450896a2af229f09`. Source changes only. Performance, codec parity and resource use are unmeasured.

## Hypothesis

A strict native queue can reuse encoded pictures when adjacent modules request the same video with different soundtracks. The exporter already keys packets independently of sound. Give each module its original settings and a separate turn through the exporter. Each turn still owns its audio, muxer, error, progress, cleanup and publication. A successful one-picture CPU queue preview can also leave a processed float layer for a repeat at a different destination.

## Counterexamples

A silent preview and a delivery with audio can have identical video keys. Copying the preview would lose the soundtrack. A simultaneous second writer could also take the first writer's directory lock or spend space needed to finish it. An audio spectrum can draw sound into the picture. A hidden track matte can read an external file, and a same-size replacement can keep its timestamp. A viewer frame may be quantized or come from a failed GPU pass. These cases rule out copying visible files, starting a later writer early and importing arbitrary preview pixels.

## Limits

Keep the existing native opt-ins for private temporary storage and finished CPU layer reuse. Restrict packet sharing to contiguous unsplit movies of one strict item with matching video and sampling settings. Walk all layers of each reachable composition, including hidden and nested inputs. Refuse unknown dependencies. The exporter still has to establish its own frame, stream and rate history keys. Preserve the existing configured disk cache and ordinary export fallback. Validate the actual destination and receipt of each queue preview separately. The interactive viewer supplies no proof of successful production here and stays isolated.

## Later kill test

Compare three generated deliveries with audio off, on and changed channel settings against three fresh exports. Independently decode and compare pictures, track presence, samples, cadence and duration. Include a changed crop, rate, depth, nested dependency, proxy, hidden matte, audio visualization and a split module. Inject a failed first commit, a late second error, a stop during the second output, a pre-existing leaf and exhausted cache space. Require the earlier commit to survive and later destinations to remain untouched on failure. Repeat a strict CPU preview under a new path, then edit the solid, switch backend, close the project and fail after drawing. Reject stale pixels, suppressed errors, changed progress or publication order. Measure wall time through cleanup, memory and bytes with and without ordinary cache reuse. Reject the performance hypothesis if paired savings disappear.

# Reuse identity gate

Keep cut-anchored packet reuse, intermediate passthrough and queue fanout opt-in until the native export tests matching `identity_fuzz_` pass on the batch head. Each class must reject at least 200 independent mutations with zero wrong hits and accept its unchanged controls. A single wrong hit blocks default enablement for that class. Record the failing class, field and variant. A missing control hit also invalidates the run.

The counts below describe generated inputs. They are unmeasured. The tests exercise reuse decisions, with no throughput claim.

| Class | Designed challenges | Required behavior |
| --- | --- | --- |
| Cut-anchored quality GOP | 303 mutations plus replacement of a recorded source | A real disk entry must be usable before the edits. Every keyed mutation must have a distinct address, including relative to other mutations. Every unkeyable mutation must have no address. The old packets must never be scheduled after a change. |
| AVC intermediate passthrough | 217 recipe, layer, timing and interpretation edits plus 16 changes to registered bytes | A captured and reimported movie must link. Each edit must decline copying. A changed registration must also invalidate a previously established link before delivery. |
| AV1 fanout | 271 snapshot and recipe edits | A private stage must reject a changed queue slot. Video recipe changes must also fail the MP4 to WebM packet projection. Separate audio and delivery names may share the same video. |

## Identity boundaries

- The anchored fixture installs a short first group without changing the process environment. It uses marker packets to detect scheduling of stale data. It covers ordered composition and animation, effect seeds, font requests, solid assets, color management, depth, alpha, scale, timing, crop, resize, encoder description, codec and options. Delivery names and paths alone retain the packet address.
- Reachable expressions and third-party effect versions cannot be proved by the persisted picture walk. They must return no key. An incomplete source list, virtual source without a persistent identity, missing file or weak cached stamp must bypass packet storage. A matching picture address still needs the recorded source identities, including file-backed fonts and footage. The source test changes bytes while preserving the pathname, length and modification time.
- The legacy executable key could alias two different built-in effect or encoder implementations of equal size and modification time. Its packet namespace is retired. The replacement includes Unix device, file number and change time. Linux opens the running executable. Other Unix hosts rely on the executable path remaining bound to the running build at first lookup. Non-Unix hosts read the complete image once per process. An unavailable build identity declines persistent reuse. The suite models build changes in the stream and separately challenges the production build identification with a same-size replacement.
- The AVC fixture calls the source linker and its late media check. A provider that cannot prove the original bytes and native interpretation must decline. A changed graph or incomplete coverage requires ordinary rendering for the affected pictures.
- Fanout stages belong to one immutable queue snapshot. Their equality check does not certify a mutable external provider. Keep providers stable throughout the batch or use independent exports. The fixture challenges slot rebinding and video compatibility. It does not exercise concurrent provider changes, GPU rendering, audio mixing or ladder encoding.

These are native CPU identity tests for generated cards, text, motion, noise and imported video. They include subframe edits, alpha and Main10 settings, and odd output sizes. They do not establish decoded-pixel equivalence across the full corpus, 4K performance or cross-platform clock behavior.

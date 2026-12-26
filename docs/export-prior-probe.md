# Reusing verified 4:2:0 patch rows

This CPU movie export experiment is off by default and unmeasured. Set `EFFECTCRAFT_PRIOR_PROBE=1` to opt in. The default path retains no RGBA history and still uses [direct plane placement](sparse-convert.md) for eligible 8-bit patches.

## When a row can be reused

The previous partial draw suggests a source rectangle. Its origin can differ because of motion, clipping or unrelated changes. Before comparing any pixels, the probe requires consecutive frame indices, the same canvas width and the exact picture produced by that draw. A weak reference identifies the picture and its converter without extending the lifetime of its planes. Whole draws, failed draws, holds and batch boundaries clear the history. This includes a run of held frames with gaps between requested indices.

Both rectangles must cover complete 2×2 cells and have the same extent. The probe compares every packed RGBA byte in leading and trailing pairs of rows. Equal pairs supply the same ordered inputs to each luma and chroma calculation. A one-byte mismatch stops that edge scan. All rows between the verified bands go through the ordinary patcher in one call, including direct placement for ordinary 8-bit codes. With no matches, that call covers the entire patch. Clipped odd edges use the existing conversion and cannot seed a match.

In-place matches leave the corresponding samples alone. A full in-place match shares the picture. For movement, the probe reads Y, U and V from the previous immutable picture, even when the new middle overlaps the old source. It writes into a separate copy using canvas strides. Each translated pixel saves a conversion and adds an average of 1.5 sample copies. Comparing bytes and cloning the picture can dominate that saving.

Only existing CPU partial draws packed from RGBA8 participate, including mean-colour chroma and 10-bit conversion from those bytes. Renderer-known holds already share their picture. The probe leaves the render decision, source file tracking, codec submission schedule and packet handling unchanged.

## Diagnostics and rejection criteria

With `RUST_LOG=effectcraft_export=debug`, each processed patch logs `prior420` and a result. The sum of `still_px`, `translated_px` and `converted_px` covers only the damage rectangle. Flat backgrounds can count as translations. `retained` indicates whether the patch seeded history before any run or batch reset. At most one existing RGBA buffer of capacity up to 8 MiB per batch stays alive for comparison. This can increase peak memory. A one-frame batch cannot yield a hit.

Before adoption, require observed still and translated hits and compare disabled, enabled and full conversion on overlapping movement in both directions, isolated channel changes, odd edges, cuts, holds, gaps and constrained memory. Reject any difference in input planes, packets, decoded samples or timing metadata. Confirm the disabled path still avoids temporary planes for aligned ordinary 8-bit patches. With logging off, alternate at least five paired cold exports on the same host through flush and publication. Reject if either target case lacks a repeatable wall-time gain, any control slows by more than 1%, or peak memory exceeds budget.

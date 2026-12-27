# Export layer visibility

## Hypothesis before implementation

At `457d853f9`, each CPU draw and each damage comparison calls
`Renderer::visible_layers`. It searches the stack for a solo switch and
walks the layers again to select active video in compositing order. A strict
CPU export already has an immutable composition after render overrides.
Plan the switch decisions once in the existing opt-in effect plan
(`EFFECTCRAFT_TESSERA_LICM=1`). Keep a compact list of eligible stack
positions and their half-open time ranges. Sample time still decides which
positions draw. Sparse card sequences and many hidden layers should save
the most repeated work.

## Disproof and limits

An inactive solo layer still suppresses other layers. A card can enter and
leave between two planning samples. Compare ordered layers and rendered
pixels to an ordinary draw at both trim boundaries, between samples and
after a same-ID edit or a guide switch change. Reject on any mismatch,
stale reuse, growth with frame count or failure to resume the ordinary scan.
Keep one weak composition identity and at most 256 ranges per job. Skip
stacks below eight layers and above the existing planning cap.

Compare cold and warm elapsed time including preparation against the same
base with the same switches. Small demo and title stacks may see no gain.
Check moving cards and mixed footage with real cuts. Motion, decode and
heavy effects still run. At 4K the plan saves no pixel bandwidth. Include
odd dimensions, translucent edges and decoded 10-bit planes in comparisons.
Drop the optimization if planning and lookup cost erase the saving. No
builds, tests or performance measurements have run for this change.

## Implementation

The first eligible CPU batch prepares the list before the canvas memory
decision. A small pixel cache can still use it. The job owns one list,
with no frame history or pixel buffers. A query needs the same job number,
composition ID, live composition allocation and guide policy. A missing
plan, mismatched identity or invalid position uses the original scan.
Each query still scans the eligible ranges, so the worst case remains
linear in the stack size.

The unrun regressions compare an odd-sized masked card scene against
ordinary rendering through a solo interval, a guide change and a trim
edit. A second scene puts a visible layer beyond the planning cap.

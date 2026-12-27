# PNG8 repeat and redraw census

Use a successful, single-job export to an empty output directory. Preserve the
project's renderer and disk cache settings. Capture stderr with
`EFFECTCRAFT_PNG_CENSUS=1 RUST_LOG=effectcraft_cover=trace` on the export
process. Disable per-frame profiling, which suppresses held keys. Save the
exact binary revision and job settings with the trace. Only pair a trace
with files produced by that invocation. The analyzer checks numbering and
frame counts but cannot authenticate a matching directory.

```sh
python3 bench/png_census.py title cold title.log 'out/title-%05d.png' > title.json
python3 bench/png_corpus.py title.json grid.json moving.json
python3 -B -m unittest discover -s bench -p test_png_census.py
```

Use FFmpeg with framehash and fps_mode support. Re-run the same project
with populated caches into a second empty directory for iterative results.
Keep cold and iterative results separate. Include title, grid, cards,
moving, movinglong, zoom, titlemb, alpha, matte, hidden blur, empty precomp,
adjustment and dense noise, plus 4K variants. Record a dense and an already
held control. Check that GPU attachment and disk configuration actually
appear in the trace. Attachment does not imply selection. The renderer
field gives the choice after each batch, which can include Auto probes.
Cuts-only movie export and hardware video encoding are outside this PNG
measurement. They have no implied zero or speedup.

## Interpretation

* Independent RGBA hashes identify adjacent equal outputs after rendering.
  Equality is an oracle for opportunities, never authorization to skip work.
  The unlimited-history column also includes nonadjacent returns. It
  assumes free retention and lookup and overlaps the adjacent column.
* A representative enters the encode path, which can still hit a matte or
  RGBA cache. Shared draws report returned whole or patch footprints.
  Other draws count full-frame requests, including potential preview hits.
  File hits, carry, held followers and representatives partition ordinary
  batches. Cycle replay accounts for the tail. A carry can still need pixels.
  Avoided request pixels are relative to one full output request per frame.
* Candidate share charges every batch containing a repeated representative
  or draw once, including unrelated work in that batch. The denominator
  runs from export start through sequence completion. Callbacks, setup,
  replay and diagnostics can contribute to it. This screens only residual
  draw/encode work on repeats. It cannot bound savings from replacing
  planning or publication. A share below 25% kills this principal route
  for that trace. Below 69/169 even free candidate batches cannot yield
  1.69×. Above it, compare matched uninstrumented ablations before claiming
  any win. Trace I/O can perturb scheduling and the Auto choice.
* Layer visits include nested work and trials. Missing layer logs are
  unknown. Matte exterior area and trimmed source pixels describe different
  operations and are never added to frame savings. A zero cover means no
  hidden layer was proved. Several underlying eligibility checks can share
  a decline reason. Inspect observed scene lists, including declines, before
  promoting a path. A firing in fewer than two distinct scenes warrants
  only a cheap check absent template evidence. Repeated trials count once.

## H97 exclusive PNG encode screen

Use `png_encode.screen` independently of the adjacent-repeat verdict. Each
representative except an RGBA or matte file hit requests one PNG encode.
A full disk hit, carry, held follower or cycle replay needs none. Sum the
wall of serial batches with at least one encode once each and divide by
the same sequence's elapsed export wall. This gives `upper_share`. No
worker times enter that sum. The receipts cannot separate compression
from rendering, packing or publication inside a batch. The lower bound
is zero even when all pictures are unique.

Only a ceiling strictly below 15% screens out the encoder route for the
observed trace. At or above 15% the result remains unresolved. A 90%
mixed batch could contain almost no exposed compression. The bounds
describe traced wall, not a measured speedup. Reanalyze old raw traces
to populate the field. Older JSON reports retain a null bound in the
corpus summary.

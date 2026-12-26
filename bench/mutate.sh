#!/bin/bash
# Breaks the encoders on purpose, one thing at a time: the tests must notice each. Run in craft-libs
V=crates/video/src bad=0
# A failure on the unmodified patch would otherwise count as detecting every mutation.
rest_tests() {
  CRAFT_MEDIA_REQUIRE_ORACLES=1 cargo test -q -p craft-video --no-default-features --features vp9,av1,threads --lib --test it --no-fail-fast -- rest
}
rest_tests || { echo "Unmodified rest tests failed"; exit 1; }
try() { # NAME FILE FROM TO
  python3 - "$2" "$3" "$4" <<'P' || { echo "$1: NOT APPLIED"; bad=1; return; }
import sys
p, a, b = sys.argv[1:]; s = open(p).read(); assert s.count(a) >= 1, a; open(p, 'w').write(s.replace(a, b, 1))
P
  rest_tests > m.txt 2>&1
  if grep -q '^error' m.txt && ! grep -q 'test result: FAILED' m.txt; then echo "$1: DID NOT COMPILE"; grep -m3 '^error' m.txt; bad=1
  elif grep -q 'test result: FAILED' m.txt; then echo "$1: noticed by $(grep -oE '^    [a-z0-9_:]+$' m.txt | sort -u | tr -d '\n')"; else echo "$1: NOT NOTICED"; bad=1; fi
  git checkout -q -- "$2" 2>/dev/null; cp "$2.kept" "$2"
}
for f in $V/rest.rs $V/vp9/encode/{mod,tile,lf,tables}.rs $V/av1/encode/{mod,decide}.rs; do cp $f $f.kept; done
try "VP9: still pictures filtered" $V/vp9/encode/mod.rs 'qidx, level: 0,' 'qidx, level: 20,'
try "VP9: contexts of coefficients kept" $V/vp9/encode/tile.rs 'left[(r & 7) * n4..][..n8 * n4].fill(0);' ''
try "VP9: vector candidates of 16x16" $V/vp9/encode/tile.rs 'BLOCK_64X64 => &MV_REF_64X64' 'BLOCK_64X64 => &MV_REF_16X16'
try "VP9: edges inside a block at rest filtered" $V/vp9/encode/lf.rs 'let n8 = side8(size);' 'let n8 = side8(size).min(2);'
try "VP9: samples beyond the edge" $V/vp9/encode/tile.rs 'to[row.len()..].fill(row[row.len() - 1]);' ''
try "AV1: still pictures filtered" $V/av1/encode/mod.rs 'self.frame_obu(false, qidx, 0, &tile)' 'self.frame_obu(false, qidx, 20, &tile)'
try "AV1: adapted CDFs not kept" $V/av1/encode/mod.rs 'lf_level: 0, cdfs, rest' 'lf_level: 0, cdfs: refr.cdfs.clone(), rest'
try "AV1: samples of blocks at rest" $V/av1/encode/decide.rs 'self.keep_samples(refr, c * 4, r * 4);' ''
try "what changed rests" $V/rest.rs 'let same = each(src, |r, c| rows(src, r, c).eq(rows(source, r, c)));' 'let same = each(src, |r, c| rows(src, r, c).eq(rows(source, r, c)) || true);'
try "drift not looked at" $V/rest.rs 'found.error / 16' 'u64::MAX / 2'
try "a finer quantiser not looked at" $V/rest.rs 'q >= found.q' 'q.max(found.q) >= found.q'
try "freeze after the first improvement" $V/rest.rs 'if !rows(before, r, c).eq(rows(after, r, c))' 'if false'
try "AV1: compare unclamped input" $V/rest.rs 'x.min(max) == y' 'x == y'
try "no drift allowance" $V/rest.rs 'found.error / 16' '0'
exit $bad

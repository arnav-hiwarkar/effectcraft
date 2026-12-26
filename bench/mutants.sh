#!/bin/bash
# A compile error or missing test cannot kill a mutant.
set -eu
cd "$1"
D=crates/video/src/h264/encode
work=$(mktemp -d)
suite() {
    cargo test -p craft-video --no-default-features --features h264,threads --lib encode::tests > "$work/lib" 2>&1 && lib=0 || lib=$?
    cargo test -p craft-video --no-default-features --features h264,threads --test it what_rests > "$work/it" 2>&1 && it=0 || it=$?
    cat "$work/lib" "$work/it" > "$work/log"
    grep -E '^test .* (ok|FAILED)$|^error' "$work/log" || true
}
suite
if (( lib || it )); then cat "$work/log"; exit 1; fi
for t in what_rests_is_coded_as_without_resting a_coarser_quantiser_is_looked_at_again what_rests_decodes_as_reconstructed; do
    grep -qE "^test .*$t \.\.\. ok$" "$work/log"
done
failed=0
m() {
    echo "== $1"
    cp "$D/$2" "$work/clean"
    python3 - "$D/$2" "$3" "$4" <<'PY'
import pathlib, sys
p, old, new = sys.argv[1:]
path = pathlib.Path(p)
src = path.read_text()
if src.count(old) != 1:
    sys.exit("mutation site is absent or ambiguous")
path.write_text(src.replace(old, new))
PY
    suite
    cp "$work/clean" "$D/$2"
    if (( !lib && !it )) || grep -qE '^error(\[|: could not compile)' "$work/log" ||
       ! grep -qE '^test .* (\.\.\. )?FAILED$' "$work/log"; then
        echo "unproven mutant $1"
        cat "$work/log"
        failed=1
    fi
}
m source rest.rs 'f.source == source && references.iter()' 'f.source <= source && references.iter()'
m reference rest.rs 'r.numbers[i] == f.reference)' 'r.numbers[i] >= f.reference)'
m quantiser rest.rs 'f.skip.at(st, qp(i))' '(f.skip.at(st, qp(i)) || qp(i) > 0)'
m coarser rest.rs '(known >> qp) & 1 != 0' '(known << (63 - qp)) != 0'
m twoRefs rest.rs 'r.numbers[i] != reference)' 'r.numbers[i] > u64::MAX - 1)'
m deblocked rest.rs '!alone || same_block(now, &reference.frame, mx, my)' 'alone || !alone'
m motionP slice/macroblock.rs 'self.pskip_mv(mx, my) != Mv::ZERO' 'mx > 9999'
m motionB slice/macroblock.rs 'mvs != [[Mv::ZERO; 4]; 2]' 'mx > 9999'
exit "$failed"

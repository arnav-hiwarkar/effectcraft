#!/usr/bin/env bash
set -uo pipefail
st=0
step() { echo "=== $*"; }
step fmt; cargo fmt --all --check || st=1
step clippy; cargo clippy -p effectcraft-render -p effectcraft-gpu --all-targets -- -D warnings 2>&1 | grep -E "^(error|warning)|Finished" | grep -v "profile package\|workspace.package" ; [ ${PIPESTATUS[0]} -eq 0 ] || st=1
step "new tests"
cargo nextest run -p effectcraft-render -p effectcraft-gpu --no-fail-fast -E 'test(a_stencil_or_silhouette) | test(stroked_stencil_and_silhouette) | test(layer_styles_collapsed) | test(motion_blur_accumulates) | test(a_moving_styled_layer)' 2>&1 | grep -E "PASS|FAIL|Summary|over tolerance|max" | head -40 || st=1
step "full render + gpu + engine style/stroke tests"
cargo nextest run -p effectcraft-render -p effectcraft-gpu --no-fail-fast 2>&1 | grep -E "FAIL|Summary" | tail -n 20; [ ${PIPESTATUS[0]} -eq 0 ] || st=1
cargo nextest run -p effectcraft-engine --no-fail-fast -E 'test(/styl|stroke/)' 2>&1 | grep -E "FAIL|Summary" | tail -n 10; [ ${PIPESTATUS[0]} -eq 0 ] || st=1
step "red: styles.rs from the previous head 1c337484, tests kept"
git checkout 1c337484f58e404069301602f4ca77613abfd964 -- crates/render/src/styles.rs
cargo nextest run -p effectcraft-render --no-fail-fast -E 'test(a_stencil_or_silhouette)' 2>&1 | grep -E "ring|away|PASS|FAIL|Summary" | head
git checkout HEAD -- crates
step "main 40a9e70b product code, tests kept"
git checkout 40a9e70bf3cf69671cec237faa132309f650643c -- crates/render/src crates/gpu/src/walk.rs
git checkout HEAD -- crates/render/src/tests/styles.rs
cargo nextest run -p effectcraft-render --no-fail-fast -E 'test(a_stencil_or_silhouette)' 2>&1 | grep -E "ring|away|PASS|FAIL|Summary|error" | head
git checkout HEAD -- crates
exit $st

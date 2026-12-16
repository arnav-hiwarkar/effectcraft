#!/usr/bin/env bash
set -uo pipefail
st=0
step() { echo "=== $*"; }
step fmt; cargo fmt --all --check || st=1
step clippy; cargo clippy -p effectcraft-render -p effectcraft-gpu --all-targets -- -D warnings || st=1
step "render + gpu + engine style/stroke/motion/cache tests"
cargo nextest run -p effectcraft-render -p effectcraft-gpu -p effectcraft-engine --no-fail-fast -E 'test(/styl|stroke|motion|blur|cache|layer_styles/)' 2>&1 | tail -n 60 || st=1
step "full render + gpu crates"
cargo nextest run -p effectcraft-render -p effectcraft-gpu --no-fail-fast 2>&1 | grep -E "FAIL|Summary|PASS.*(styled|motion)" | tail -n 40 || st=1
step "red: product code from the PR head 157f18b6, tests kept"
git checkout 157f18b60666cd9d779dd22f1c6598d2865c1d8c -- crates/render/src/layers.rs crates/render/src/lib.rs crates/gpu/src/walk.rs
cargo nextest run -p effectcraft-render --no-fail-fast -E 'test(a_moving_styled_layer)' 2>&1 | grep -E "off the per|PASS|FAIL|Summary" | head
cargo nextest run -p effectcraft-gpu --no-fail-fast -E 'test(motion_blur_accumulates_like_the_cpu)' 2>&1 | grep -E "PASS|FAIL|Summary" | head
step "main 40a9e70b product code, tests kept (is it a regression of this PR?)"
git checkout 40a9e70bf3cf69671cec237faa132309f650643c -- crates/render/src crates/gpu/src/walk.rs
git checkout HEAD -- crates/render/src/tests/styles.rs
cargo nextest run -p effectcraft-render --no-fail-fast -E 'test(a_moving_styled_layer)' 2>&1 | grep -E "off the per|PASS|FAIL|Summary|error" | head
git checkout HEAD -- crates
exit $st

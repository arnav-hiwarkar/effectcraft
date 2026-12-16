#!/usr/bin/env bash
set -uo pipefail
impl="crates/gpu/src/context.rs crates/gpu/src/ops.rs crates/gpu/src/shaders/kernels.wgsl crates/gpu/src/walk.rs crates/render/src/layers.rs crates/render/src/styles.rs"
echo "=== fmt"; cargo fmt --all -- --check || exit 1
echo "=== clippy"; cargo clippy -p effectcraft-render -p effectcraft-gpu --all-targets -- -D warnings 2>&1 | tail -3; [ "${PIPESTATUS[0]}" = 0 ] || exit 1
echo "=== red: new tests with the implementation of 814aabff"
git checkout 814aabff -- $impl
cargo test -q -p effectcraft-render --lib a_blended_stroke_and_its_layer 2>&1 | grep -E "panicked|backdrop|test result"; r1=${PIPESTATUS[0]}
cargo test -q -p effectcraft-gpu --lib a_blended_stroke 2>&1 | grep -E "panicked|backdrop|test result"; r2=${PIPESTATUS[0]}
git checkout HEAD -- $impl
echo "red render=$r1 gpu=$r2 (expect nonzero)"; [ "$r1" != 0 ] && [ "$r2" != 0 ] || exit 1
echo "=== green: render + gpu lib at HEAD"
cargo test -p effectcraft-render -p effectcraft-gpu --lib 2>&1 | grep -E "^test result|FAILED|panicked"; exit ${PIPESTATUS[0]}

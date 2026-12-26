#!/usr/bin/env bash
set -euo pipefail
out="$GITHUB_WORKSPACE/evidence"
failed=0
check() {
    local name=$1 rc=0
    shift
    echo "::group::$name"
    "$@" 2>&1 | tee "$out/$name.txt" || rc=$?
    echo "::endgroup::"
    echo "$name $rc" | tee -a "$out/status.txt"
    if ((rc)); then
        echo "::error::$name failed ($rc)"
        failed=1
    fi
}

cd "$GITHUB_WORKSPACE/app"
packages=(-p effectcraft-raster -p effectcraft-render -p effectcraft-export -p effectcraft-engine)
check fmt cargo fmt --all --check
check clippy cargo clippy --locked "${packages[@]}" --all-targets -- -D warnings
check tests cargo test --locked --no-fail-fast "${packages[@]}"
check wasm-target rustup target add wasm32-unknown-unknown
check wasm cargo check --locked -p effectcraft-export --target wasm32-unknown-unknown

cd "$RUNNER_TEMP/lib"
video=(-p craft-video --features prores,h264,hevc,vp9,av1,threads)
check lib-fmt cargo fmt -p craft-video --check
check lib-clippy cargo clippy "${video[@]}" --all-targets -- -D warnings
# The proxy patch contained three tests absent from the actual patch.
# Append only those tests after checking the unmodified tree. Record the
# complete test-only diff so the production inputs can be audited separately.
git diff --exit-code -- crates/video
cat "$GITHUB_WORKSPACE/driver/bench/tails/hevc.rs" >> crates/video/tests/it/hevc/main.rs
cat "$GITHUB_WORKSPACE/driver/bench/tails/prores.rs" >> crates/video/src/prores/encode.rs
git diff -- crates/video > "$out/additional-tests.diff"
check lib-tests cargo test --no-fail-fast "${video[@]}"
for case_name in what_appears_costs_no_more_than_alone parts_that_move_apart_are_found the_search_leaves_out_nothing_that_matters; do
    grep -F "::$case_name ... ok" "$out/lib-tests.txt" || failed=1
done
exit "$failed"

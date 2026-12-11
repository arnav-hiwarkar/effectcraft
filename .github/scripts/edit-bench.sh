#!/usr/bin/env bash
set -euo pipefail

# Bench-gate adapter for `xtask bench --edit-replay`: edit, undo and redo latency of each side's
# effectcraft-cli, driven by the head harness. The workload is generated, so the REFSET cell only
# selects the tier and no export format is involved.
if [[ "$BENCH_CASE/$BENCH_EDIT/$BENCH_FORMAT" != T0-demo/e0/none ]]; then
    echo 'This adapter runs T0-demo/e0/none' >&2
    exit 2
fi

case "$1" in
    prepare)
        sudo apt-get update
        sudo apt-get install -y pkg-config libxkbcommon-dev libwayland-dev libx11-dev \
            libxcb1-dev libxcursor-dev libxrandr-dev libxi-dev libfontconfig1-dev \
            libfreetype-dev libgl1-mesa-dev libasound2-dev nasm
        rustup toolchain install 1.95 --profile minimal
        ;;
    build)
        # A single head harness keeps the replay and its outcome checks identical on both sides.
        if [[ ! -x "$BENCH_SHARED/harness/release/xtask" ]]; then
            cargo +1.95 build --locked --release -p xtask \
                --manifest-path "$HEAD_DIR/Cargo.toml" --target-dir "$BENCH_SHARED/harness"
        fi
        CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
            cargo +1.95 build --locked --release -p effectcraft-cli --target-dir "$BENCH_BUILD_DIR"
        ;;
    sample)
        # The report (p50/p95 per operation, VmHWM, outcome digests) goes to stdout, which the
        # gate keeps in its evidence logs; a wrong final state exits non-zero.
        exec "$BENCH_SHARED/harness/release/xtask" bench --edit-replay 10 \
            --bin "$BENCH_BUILD_DIR/release/effectcraft-cli" --dir "$BENCH_OUTPUT_DIR/edit-replay"
        ;;
    *)
        echo "Unknown benchmark adapter phase: $1" >&2
        exit 2
        ;;
esac

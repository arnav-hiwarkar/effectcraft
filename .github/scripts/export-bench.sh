#!/usr/bin/env bash
set -euo pipefail

# T0 is the standard EffectCraft e0 control. Other REFSET cells supply their own adapter.
if [[ "$BENCH_CASE/$BENCH_EDIT/$BENCH_FORMAT" != T0/e0/gif ]]; then
    echo 'This adapter runs T0/e0/gif' >&2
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
        # A single head harness keeps the measurement and fixture code identical on both sides.
        if [[ ! -x "$BENCH_SHARED/harness/release/xtask" ]]; then
            cargo +1.95 build --locked --release -p xtask \
                --manifest-path "$HEAD_DIR/Cargo.toml" --target-dir "$BENCH_SHARED/harness"
        fi
        CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
            cargo +1.95 build --locked --release -p effectcraft-cli --target-dir "$BENCH_BUILD_DIR"
        ;;
    sample)
        exec "$BENCH_SHARED/harness/release/xtask" bench --scenario demo --quick \
            --format "$BENCH_FORMAT" --bin "$BENCH_BUILD_DIR/release/effectcraft-cli" \
            --pin-matrix --probe-report "$BENCH_PROBES"
        ;;
    *)
        echo "Unknown benchmark adapter phase: $1" >&2
        exit 2
        ;;
esac

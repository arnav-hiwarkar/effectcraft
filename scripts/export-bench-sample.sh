#!/usr/bin/env bash
set -euo pipefail

case "$1" in
    prepare)
        sudo apt-get update
        sudo apt-get install -y pkg-config libxkbcommon-dev libwayland-dev libx11-dev \
            libxcb1-dev libxcursor-dev libxrandr-dev libxi-dev libfontconfig1-dev \
            libfreetype-dev libgl1-mesa-dev libasound2-dev nasm
        rustup toolchain install 1.95 --profile minimal
        ;;
    build)
        CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
            cargo +1.95 build --locked --release -p effectcraft-cli --target-dir "$BENCH_BUILD_DIR"
        ;;
    sample)
        exec "$BENCH_BUILD_DIR/release/effectcraft-cli" render --demo --format gif \
            --start 0 --end 2 --resolution quarter --out "$BENCH_OUTPUT_DIR/output.gif" \
            --json > "$BENCH_REPORT"
        ;;
    *)
        exit 2
        ;;
esac

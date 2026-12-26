#!/bin/bash
set -eu
status=0
check() {
    echo "== $*"
    "$@" || status=1
}
check cargo fmt -p craft-video --check
check cargo clippy -p craft-video --no-default-features --features h264,threads --all-targets -- -D warnings
check cargo clippy -p craft-video --no-default-features --features h264-encode -- -D warnings
check cargo test -p craft-video --no-default-features --features h264,threads h264
check cargo test -p craft-video --no-default-features --features h264 what_rests
check bash "$GITHUB_WORKSPACE/bench/mutants.sh" "$PWD"
exit "$status"

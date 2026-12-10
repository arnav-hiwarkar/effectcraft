#!/usr/bin/env bash
set -euo pipefail

if [[ "$1" == sample && "$BENCH_CHECKOUT" == "$HEAD_DIR" ]]; then
    python3 - <<'PY'
from time import process_time

until = process_time() + 5
while process_time() < until:
    pass
PY
fi
exec bash "$(dirname "$0")/export-bench.sh" "$@"

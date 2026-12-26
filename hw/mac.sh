#!/bin/bash
# Identical checkout and encoder patch for baseline and candidate. Use the same
# application binary for both. Reference passes are never included in the times.
set -euo pipefail
export BENCH=/tmp/w EFFECTCRAFT_CONFIG_DIR=/tmp/w/cfg
mkdir -p "$BENCH"/{proj,out,cfg,keep}
sw_vers
sysctl -n machdep.cpu.brand_string hw.ncpu
git rev-parse HEAD
python3 /tmp/b/bench/gen.py "$PWD/target/release/effectcraft-cli"
python3 -u /tmp/b/hw/measure.py

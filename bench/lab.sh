#!/bin/bash
# H.264: time per mini-GOP by how much of it changed, and where the time goes
s=$1; n=$(($(stat -c %s $s.yuv)/3110400)); nproc
for i in 1 2 3; do QPS=1 ./lab $s.yuv 1920 1080 $n 20000; done
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
perf record -q -F 1999 -o p.data ./lab $s.yuv 1920 1080 $n 20000
perf report -i p.data --no-children --stdio -F overhead,symbol 2>/dev/null | grep -v '^#' | grep . | cut -c1-150 | head -45

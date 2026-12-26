#!/bin/bash
# H.264 as it is (LAB=0) and with what rests left alone: time by how much changed, what rests, stages, the same bytes, functions
s=$1; n=$(($(stat -c %s $s.yuv)/3110400)); nproc
for r in 20000 4000 20; do for i in 1 2 3; do for l in 0 ""; do LAB=$l QPS=1 ./lab $s.yuv 1920 1080 $n $r o$l.h264; done; done
cmp o0.h264 o.h264 && echo "$r: the same bytes"; echo "ffmpeg errors: $(ffmpeg -v error -i o.h264 -f null - 2>&1 | wc -l)"; done
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
for l in 0 ""; do echo "perf [$l]"; LAB=$l perf record -q -F 1999 -o p.data ./lab $s.yuv 1920 1080 $n 20000 >/dev/null
perf report -i p.data --no-children --stdio -F overhead,symbol 2>/dev/null | grep -v '^#' | grep . | cut -c1-130 | head -24; done

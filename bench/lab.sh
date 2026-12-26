#!/bin/bash
# H.264 as it is (LAB=0) and with what rests left alone: time by how much changed, the same bytes, stages, functions
s=$1; n=$(($(stat -c %s $s.yuv)/3110400)); nproc
for r in 20000 4000 20; do for i in 1 2 3; do for l in 0 ""; do LAB=$l ./lab $s.yuv 1920 1080 $n $r o$l.h264; done; done
cmp o0.h264 o.h264 && echo "$r: the same bytes"; echo "ffmpeg errors: $(ffmpeg -v error -i o.h264 -f null - 2>&1 | wc -l)"; done
QPS=1 ./lab $s.yuv 1920 1080 $n 20000 | tail -1
LAB=P ./lab $s.yuv 1920 1080 $n 20000 2>&1 | awk '/^P /{n[$2]++;s[$2]+=$3;a[$2]+=$4;if($3==$4)w[$2]++} END{for(k in n)print k,n[k],"pictures,",w[k]+0,"in full at rest,",100*s[k]/a[k]"% of macroblocks"}'
for l in 0T T; do echo "[$l] ms per picture"; LAB=$l ./lab $s.yuv 1920 1080 $n 20000 2>&1 | awk -v n=$n '/^T /{t[$2]+=$3} END{for(k in t)printf "%s %.2f  ",k,t[k]/1000/n; print ""}'; done
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
for l in 0 ""; do echo "perf [$l]"; LAB=$l perf record -q -F 1999 -o p.data ./lab $s.yuv 1920 1080 $n 20000 >/dev/null
perf report -i p.data --no-children --stdio -F overhead,symbol 2>/dev/null | grep -v '^#' | grep . | cut -c1-130 | head -24; done

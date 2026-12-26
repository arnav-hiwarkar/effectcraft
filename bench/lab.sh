#!/bin/bash
# LAB flags, QP, ms/frame, bytes, PSNR y u v
s=$1
for qp in 12 20 28; do for l in "" FAGQD FAGQDT FAGQDTS FAGQDR FAGQDTR FAGQDTSR ""; do LAB=$l ./lab $s.yuv 1920 1080 40 $qp; done; done
P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1)
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
for l in "" FAGQDTSR; do LAB=$l $P record -q -F 499 -e cpu-clock -o p.data ./lab $s.yuv 1920 1080 40 20
$P report -i p.data --no-children -g none --percent-limit 0.7 --stdio 2>/dev/null | grep -v '^#' > prof-$l.txt; done

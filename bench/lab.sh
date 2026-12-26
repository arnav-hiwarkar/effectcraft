#!/bin/bash
# LAB flags, QP, ms/frame, bytes, PSNR y u v worst-y ; then rav1e oracle lines
s=$1
for qp in 40 90 150; do for l in "" LE g W G LETgHNBC LETWHNBC LETGHNBC LETWHNB ""; do LAB=$l ./lab $s.yuv 1920 1080 40 $qp; done; done
# rav1e oracle (BSD, already a craft-libs optional dep): speed x quantizer, PSNR via ffmpeg decode
for sp in 6 8 10; do for q in 60 100 140 180; do
  ./rav1e_lab $s.yuv 1920 1080 40 $sp $q /tmp/r.av1
  ffmpeg -v info -f av1 -i /tmp/r.av1 -f rawvideo -pix_fmt yuv420p -s 1920x1080 -i $s.yuv -lavfi "[0:v][1:v]psnr" -f null - 2>&1 | grep -o "PSNR y:[0-9.]* u:[0-9.]* v:[0-9.]* average:[0-9.]*" | tail -1
done; done
P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1)
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
for l in "" LETWHNBC; do LAB=$l $P record -q -F 499 -e cpu-clock -o p.data ./lab $s.yuv 1920 1080 40 90
$P report -i p.data --no-children -g none --percent-limit 0.7 --stdio 2>/dev/null | grep -v '^#' > prof-$l.txt; done

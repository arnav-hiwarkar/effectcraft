#!/bin/bash
# What leaving alone what rests gives VP9 and AV1. LAB: 0 as before, none: as built, M: also next to what changes
s=$1; n=$(($(stat -c %s $s.yuv)/3110400)); [ $n -gt 150 ] && n=150; nproc
bad=0
for c in vp9 av1; do
  for i in 1 2 3 4 5; do for l in 0 "" M; do LAB=$l ./lab $c $s.yuv 1920 1080 $n 20000 > t.txt; head -1 t.txt | sed 's/^/TIME /'; [ $i = 1 ] && tail -n +2 t.txt; done; done
  [ $c = vp9 ] && R="30 50 70 85 2000 20000" || R="60 100 150 200 2000 20000"
  for r in $R; do for l in 0 "" M; do
    o=$c-$r-$l.ivf; x=$(LAB=$l ./lab $c $s.yuv 1920 1080 $n $r $o)
    held=$(echo "$x" | grep -o 'digest .*' | cut -d' ' -f2)
    shown=$(ffmpeg -v error -xerror -i $o -fps_mode passthrough -f rawvideo -pix_fmt yuv420p - 2>err.txt | ./lab digest)
    [ "$held" = "$shown" ] && [ ! -s err.txt ] || { echo "DECODES TO SOMETHING ELSE: $o $held $shown $(head -c 300 err.txt)"; bad=1; }
    mv $o.psnr $c-$r-$l.psnr; rm $o; done; done
  python3 bench/quality.py $c $R
done
exit $bad

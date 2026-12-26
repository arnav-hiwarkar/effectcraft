#!/bin/bash
# Only explicit N (unchanged neighbours) and M (block alone) enable lab reuse.
set -euo pipefail
s=$1
bytes=$(stat -c %s "$s.yuv")
if (( bytes == 0 || bytes % 3110400 != 0 )); then
  echo "Expected complete 1920x1080 YUV420 pictures in $s.yuv" >&2
  exit 1
fi
n=$((bytes / 3110400))
if (( n > 150 )); then n=150; fi
nproc
bad=0
for c in vp9 av1; do
  times="$c-times.txt"
  : > "$times"
  for i in 1 2 3 4 5; do
    for l in 0 N M; do
      LAB=$l ./lab "$c" "$s.yuv" 1920 1080 "$n" 20000 > t.txt
      sed -n '1s/^/TIME /p' t.txt | tee -a "$times"
      if (( i == 1 )); then tail -n +2 t.txt; fi
    done
  done
  if [[ $c == vp9 ]]; then rates=(30 50 70 85 2000 20000); else rates=(60 100 150 200 2000 20000); fi
  for r in "${rates[@]}"; do
    for l in 0 N M; do
      o=$c-$r-$l.ivf
      x=$(LAB=$l ./lab "$c" "$s.yuv" 1920 1080 "$n" "$r" "$o")
      held=$(awk '/ digest / {print $NF}' <<< "$x")
      if ! shown=$(ffmpeg -v error -xerror -i "$o" -fps_mode passthrough -f rawvideo -pix_fmt yuv420p - 2>err.txt | ./lab digest) ||
         [[ ! $held =~ ^[0-9a-f]{16}$ || $held != "$shown" || -s err.txt ]]; then
        echo "DECODES TO SOMETHING ELSE: $o $held $shown $(head -c 300 err.txt)"
        bad=1
      fi
      mv "$o.psnr" "$c-$r-$l.psnr"
      rm "$o"
    done
  done
  # Collect both codecs even when the first misses a quality or elapsed-time limit.
  python3 bench/quality.py "$c" "$s" "$n" "${rates[@]}" || bad=1
done
exit "$bad"

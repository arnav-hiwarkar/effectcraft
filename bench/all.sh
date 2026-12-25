#!/bin/bash
# Exports with each build and allocator, interleaved, then where the time goes.
D=$(dirname "$0"); mkdir -p $BENCH/proj $BENCH/out; L=/usr/lib/x86_64-linux-gnu
R="python3 $D/run.py"
python3 $D/gen.py $BENCH/cli-base
echo '## profiles'
P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
for p in title moving moving4k demo; do for f in h264 prores; do
  if [ $p = demo ]; then S=(--demo --comp "EffectCraft Intro"); else S=(--project $BENCH/proj/$p.ecproj --comp Main); fi
  e=mp4; [ $f = prores ] && e=mov
  $P record -q -F 499 -g -e cpu-clock -o $BENCH/perf.data $BENCH/cli-base render "${S[@]}" --out $BENCH/out/p-$p.$e --format $f 2>&1 | tail -2
  $P report -i $BENCH/perf.data --no-children -g none --percent-limit 0.4 --stdio 2>/dev/null | grep -v '^#' > $BENCH/perf-$p-$f.txt
  echo "-- $p $f"; head -32 $BENCH/perf-$p-$f.txt
done; done
echo '## held frames'
for rep in 1 2; do
  for p in title titlemb title4k moving demo; do for f in h264 prores png; do
    for b in base held; do $R $b cli-$b $p $f; done
  done; done
done
echo '## allocators'
for rep in 1 2; do
  for p in moving moving4k demo; do for f in h264 prores; do
    $R glibc cli-base $p $f
    $R glibc-keep cli-base $p $f MALLOC_TOP_PAD_=268435456 MALLOC_TRIM_THRESHOLD_=4294967296 MALLOC_MMAP_MAX_=0
    $R jemalloc cli-base $p $f LD_PRELOAD=$L/libjemalloc.so.2
    $R mimalloc cli-base $p $f LD_PRELOAD=$L/libmimalloc.so.2
    $R tcmalloc cli-base $p $f LD_PRELOAD=$L/libtcmalloc_minimal.so.4
  done; done
done
echo '## other formats'
for f in hevc webm av1; do timeout 600 $R base cli-base moving $f; done

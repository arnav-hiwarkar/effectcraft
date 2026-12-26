#!/bin/bash
# One part of the measurements: exports with each build or allocator interleaved, or profiles.
D=$(dirname "$0"); mkdir -p $BENCH/proj $BENCH/out; L=/usr/lib/x86_64-linux-gnu
R="timeout 900 python3 $D/run.py"
[ -e $BENCH/cli-base ] || cp $BENCH/cli-short $BENCH/cli-base
python3 $D/gen.py $BENCH/cli-base
case $1 in
profile)
  P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
  for p in title moving moving4k cards demo; do for f in h264 prores; do
    if [ $p = demo ]; then S=(--demo --comp "EffectCraft Intro"); else S=(--project $BENCH/proj/$p.ecproj --comp Main); fi
    e=mp4; [ $f = prores ] && e=mov
    $P record -q -F 499 -g -e cpu-clock -o $BENCH/perf.data $BENCH/cli-base render "${S[@]}" --out $BENCH/out/p-$p.$e --format $f 2>&1 | tail -2
    $P report -i $BENCH/perf.data --no-children -g none --percent-limit 0.4 --stdio 2>/dev/null | grep -v '^#' > $BENCH/perf-$p-$f.txt
    echo "-- $p $f"; head -32 $BENCH/perf-$p-$f.txt
  done; done;;
held|backdrop)
  ps="title titlemb title4k moving demo"; [ $1 = backdrop ] && ps="cards cards4k moving demo"
  for rep in 1 2 3; do for p in $ps; do for f in h264 prores png; do for b in base $1; do $R $b cli-$b $p $f; done; done; done; done;;
damage-*)
  ps='title titlemb title4k moving'; [ $1 = damage-b ] && ps='cards cards4k demo'
  for rep in 1 2 3; do for p in $ps; do for f in h264 prores png webm; do for b in base damage; do $R $b cli-$b $p $f; done; done; done; done;;
alloc)
  for rep in 1 2 3; do for p in moving moving4k demo; do for f in h264 prores; do
    $R glibc cli-base $p $f
    $R glibc-keep cli-base $p $f MALLOC_TRIM_THRESHOLD_=4294967296 MALLOC_MMAP_MAX_=0
    $R jemalloc cli-base $p $f LD_PRELOAD=$L/libjemalloc.so.2
    $R mimalloc cli-base $p $f LD_PRELOAD=$L/libmimalloc.so.2
    $R mimalloc-1s cli-base $p $f LD_PRELOAD=$L/libmimalloc.so.2 MIMALLOC_PURGE_DELAY=1000
    $R tcmalloc cli-base $p $f LD_PRELOAD=$L/libtcmalloc_minimal.so.4
  done; done; done;;
formats)
  for p in moving demo; do for f in h264 prores png hevc webm av1; do $R base cli-base $p $f; done; done;;
all-*)
  fs='h264 prores png'; case $1 in all-a) ps='demo grid';; all-b) ps='moving moving4k cards';; all-c) ps='title titlemb cards4k zoom';; *) ps='moving'; fs='hevc webm av1';; esac
  for rep in 1 2 3; do for p in $ps; do for f in $fs; do for b in base basev2 all allv3; do $R $b cli-$b $p $f; done; done; done; done;;
head-*)
  for rep in 1 2 3; do for f in h264 prores png; do for b in base all h264; do $R $b cli-$b ${1#head-} $f; done; done; done;;
now-*)
  for rep in 1 2 3; do for f in png h264 prores; do for b in base fast mi; do $R $b cli-$b ${1#now-} $f; done; done; done;;
nowc-*)
  for f in hevc webm av1; do for b in base fast mi; do $R $b cli-$b ${1#nowc-} $f; done; done;;
codec-*)
  IFS=- read -r _ p f <<<$1
  one() { for b in $2; do $R $b cli-$b $p $f $1; done; }
  one '' 'base all fast mi'; one '' 'fast mi base'; one '' 'mi fast'
  case $f in prores) ;; *) one '--bitrate=8000' 'base all fast mi'; one '--bitrate=8000' 'fast mi';; esac;;
mi-*)
  case $1 in mi-a) ps='demo grid';; mi-b) ps='moving moving4k';; *) ps='title4k cards4k zoom4k';; esac
  for rep in 1 2 3; do for p in $ps; do for f in h264 prores png; do for b in all mi; do $R $b cli-$b $p $f; done; done; done; done;;
cpu-*)
  fs='h264 prores png'; case $1 in cpu-a) ps='demo moving4k';; cpu-b) ps='moving title titlemb';; *) ps='moving'; fs='hevc webm av1';; esac
  for rep in 1 2 3; do for p in $ps; do for f in $fs; do for b in base v3 pgo v3pgo; do $R $b cli-$b $p $f; done; done; done; done;;
wave-*)
  IFS=- read -r _ p f <<<$1
  S="--project $BENCH/proj/$p.ecproj --comp Main"; [ $p = demo ] && S=(--demo --comp "EffectCraft Intro") || S=($S)
  $BENCH/cli-fast render "${S[@]}" --out $BENCH/ref.mov --format prores | tail -1
  for b in base fast wave fast wave fast wave; do $R $b cli-$b $p $f REF=$BENCH/ref.mov; done;;
short-*)
  IFS=- read -r _ p f <<<$1
  S="--project $BENCH/proj/$p.ecproj --comp Main"; [ $p = demo ] && S=(--demo --comp "EffectCraft Intro") || S=($S)
  $BENCH/cli-fast render "${S[@]}" --out $BENCH/ref.mov --format prores | tail -1
  for b in wave short wave short wave short; do $R $b cli-$b $p $f REF=$BENCH/ref.mov; done;;
serial-*)
  IFS=- read -r _ p f <<<$1; P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1)
  S=(--project $BENCH/proj/$p.ecproj --comp Main); [ $p = demo ] && S=(--demo --comp "EffectCraft Intro")
  e=mp4; [ $f = webm ] && e=webm; [ $f = prores ] && e=mov
  $R short cli-short $p $f
  $P record -q -F 997 -e cpu-clock -o $BENCH/perf.data $BENCH/cli-short render "${S[@]}" --out $BENCH/out/s.$e --format $f 2>&1 | tail -1 | cut -c1-600
  $P script -i $BENCH/perf.data -F tid,cpu,time,ip,sym 2>/dev/null | python3 $D/serial.py;;
gnow-*)
  IFS=- read -r _ p f <<<$1
  S="--project $BENCH/proj/$p.ecproj --comp Main"; [ $p = demo ] && S=(--demo --comp "EffectCraft Intro") || S=($S)
  $BENCH/cli-fast render "${S[@]}" --out $BENCH/ref.mov --format prores | tail -1
  for b in base gops fast gops fast; do $R $b cli-$b $p $f REF=$BENCH/ref.mov; done;;
nested-*)
  case $1 in nested-a) ps='zoom grid zoom4k';; nested-b) ps='cards title titlemb';; *) ps='demo moving cards4k title4k';; esac
  for rep in 1 2 3; do for p in $ps; do for f in h264 prores png; do for b in base nested; do $R $b cli-$b $p $f; done; done; done; done;;
esac

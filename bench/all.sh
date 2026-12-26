#!/bin/bash
# One part of the measurements: exports with each build or allocator interleaved, or profiles.
D=$(dirname "$0"); mkdir -p $BENCH/proj $BENCH/out; L=/usr/lib/x86_64-linux-gnu
R="timeout 900 python3 $D/run.py"
[ -e $BENCH/cli-base ] || cp $BENCH/cli-all $BENCH/cli-base
case $1 in kern) rustc -O --edition 2024 -o $BENCH/kern $D/kern.rs && $BENCH/kern; exit;; conv*|cores*) sudo apt-get install -qy ffmpeg >/dev/null; bash $D/clips.sh;; esac
python3 $D/gen.py $BENCH/cli-base
case $1 in
cores-*)
  p=${1#*-}; S=(--project $BENCH/proj/$p.ecproj --comp Main); P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
  fs='h264 prores png'; case $p in clip|cards16) fs="$fs webm av1 hevc";; esac
  for f in $fs; do for c in 0 0,1 0-3 busy; do
    case $c in busy) case $f in h264|png) ;; *) continue;; esac; for i in 1 2 3 4; do (while :; do :; done) & done; T=(taskset -c 0-3);; *) T=(taskset -c $c);; esac
    case $f in h264|hevc|av1) o=$BENCH/out/x.mp4;; prores) o=$BENCH/out/x.mov;; webm) o=$BENCH/out/x.webm;; *) mkdir -p $BENCH/out/s; o="$BENCH/out/s/x_[#####].png";; esac
    echo "#### $p $f cpus $c"
    "${T[@]}" $P record -q -F 999 -g -e cpu-clock -o $BENCH/perf.data $BENCH/cli-count render "${S[@]}" --out "$o" --format $f 2>&1 | grep timing | cut -c1-160
    [ $c = busy ] && kill $(jobs -p)
    $P script -i $BENCH/perf.data -F tid,time,ip,sym 2>/dev/null | c++filt | python3 $D/phases.py
  done; done;;
conv-*)
  p=${1#*-}
  for rep in 1 2 3 4 5; do for f in png h264; do for b in all convert; do $R $b cli-$b $p $f; done; done; done
  for rep in 1 2 3; do for f in prores webm; do for b in all convert; do $R $b cli-$b $p $f; done; done; done;;
flow-*)
  p=${1#*-}; S=(--project $BENCH/proj/$p.ecproj --comp Main); P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
  for rep in 1 2 3; do for f in h264 prores hevc png; do for b in base all; do [ $rep != 1 ] && [ $f = hevc ] && continue; $R $b cli-$b $p $f; done; done; done
  for f in h264 prores hevc webm png; do
    case $f in h264|hevc) o=$BENCH/out/x.mp4;; prores) o=$BENCH/out/x.mov;; webm) o=$BENCH/out/x.webm;; *) mkdir -p $BENCH/out/s; o="$BENCH/out/s/x_[#####].png";; esac
    $P record -q -F 999 -g -e cpu-clock -o $BENCH/perf.data $BENCH/cli-count render "${S[@]}" --out "$o" --format $f 2>&1 | grep timing
    echo "#### $p $f"; $P script -i $BENCH/perf.data -F tid,time,ip,sym 2>/dev/null | c++filt | python3 $D/phases.py
    EC_FLOW=1 $BENCH/cli-count render "${S[@]}" --out "$o" --format $f 2>&1 | grep '^FLOW' > $BENCH/flow.log; python3 $D/reads.py < $BENCH/flow.log
    [ $f = h264 ] && head -60 $BENCH/flow.log
  done;;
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
grade-*)
  for rep in 1 2 3 4 5; do for f in png h264; do for b in fast grade; do $R $b cli-$b ${1#grade-} $f; done; done; done;;
flat-*)
  for rep in 1 2 3 4 5; do for f in png h264; do for b in skip flat; do $R $b cli-$b ${1#flat-} $f; done; done; done;;
touch-*)
  for rep in 1 2 3 4 5; do for f in png h264; do for b in fast touch; do $R $b cli-$b ${1#touch-} $f; done; done; done;;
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
nested-*)
  case $1 in nested-a) ps='zoom grid zoom4k';; nested-b) ps='cards title titlemb';; *) ps='demo moving cards4k title4k';; esac
  for rep in 1 2 3; do for p in $ps; do for f in h264 prores png; do for b in base nested; do $R $b cli-$b $p $f; done; done; done; done;;
esac

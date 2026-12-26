#!/bin/bash
# One part of the measurements: exports with each build or allocator interleaved, or profiles.
D=$(dirname "$0"); mkdir -p $BENCH/proj $BENCH/out; L=/usr/lib/x86_64-linux-gnu
R="timeout 900 python3 $D/run.py"
[ -e $BENCH/cli-base ] || cp $BENCH/cli-before $BENCH/cli-base
python3 $D/gen.py $BENCH/cli-base
case $1 in
gpu-lost|gpu-same|gpu-regions)
  one() { # BUILD SCENE FORMAT EXT [ARGS]
    local b=$1 p=$2 f=$3 e=$4 o file digest
    local -a S
    shift 4
    S=(--project "$BENCH/proj/$p.ecproj" --comp Main)
    [ "$p" = demo ] && S=(--demo --comp "EffectCraft Intro")
    rm -rf "${BENCH:?}/out/g" && mkdir "$BENCH/out/g" || exit 1
    o=f.$e
    [ "$e" = png ] && o='f_[#####].png'
    if ! EFFECTCRAFT_RQ_RENDERER=gpu RUST_LOG=warn,effectcraft_gpu=debug,effectcraft_export=info timeout 1200 "$BENCH/cli-$b" render --gpu "${S[@]}" --out "$BENCH/out/g/$o" --format "$f" "$@" > /tmp/g.log 2>&1; then
      tail -20 /tmp/g.log >&2
      exit 1
    fi
    for file in "$BENCH/out/g/"*; do
      if [ ! -s "$file" ]; then
        echo "Missing or empty $b $p $f output" >&2
        exit 1
      fi
    done
    digest=$(set -o pipefail; cat "$BENCH/out/g/"* | sha256sum | cut -c1-12) || exit 1
    echo "$b $p $f $* $digest lost $(grep -c 'retired$' /tmp/g.log) | $(grep -o 'gpu transfers.*' /tmp/g.log | tail -1) | $(grep -o 'gpu regions.*' /tmp/g.log | tail -1) | $(grep -o '[0-9]* GPU frame(s)' /tmp/g.log | head -1) | $(grep -o 'timing: .*' /tmp/g.log | tail -1 | cut -c1-260)"
    grep -iE 'error|panic' /tmp/g.log | cut -c1-240 | head -2; }
  case $1 in
  gpu-lost) for rep in $(seq 15); do one before moving8 h264 mp4; one gpu moving8 h264 mp4; done;;
  gpu-same) for p in moving8 odd deep; do for o in "h264 mp4" "hevc mp4" "hevc mp4 --profile main10" "av1 mp4 --profile main10" "webm webm"; do one before $p $o; one gpu $p $o; done; done
    one before moving4k hevc mp4 --profile main10; one gpu moving4k hevc mp4 --profile main10;;
  *) for p in moving moving4k cards title; do one regions $p h264 mp4; done; one regions moving4k prores mov; one regions moving4k png png; one regions demo h264 mp4;;
  esac;;
gpu-*)
  # Exports on the GPU compositor (lavapipe): the same files before and after, and what is read back.
  if [ $1 = gpu-4k ]; then ps=moving4k; else ps="moving8 odd deep"; fi
  for p in $ps; do for o in h264:mp4 h264:mp4:--bitrate=9000 hevc:mp4 hevc:mp4:--profile=main10 av1:mp4:--profile=main10 webm:webm webm:webm:--webm-codec=av1; do
    IFS=: read -r f e x <<<$o; [ $1 = gpu-4k ] && [[ $o == *9000 || $o == av1* || $o == *codec* ]] && continue
    for b in before gpu; do
      t=$(date +%s.%N); rm -f $BENCH/out/g.$e
      EFFECTCRAFT_RQ_RENDERER=gpu RUST_LOG=warn,effectcraft_gpu=debug,effectcraft_export=info timeout 900 $BENCH/cli-$b render --gpu --project $BENCH/proj/$p.ecproj --comp Main --out $BENCH/out/g.$e --format $f ${x//=/ } > /tmp/g.log 2>&1
      echo "$b $p $f $x $(echo "$(date +%s.%N)-$t" | bc | cut -c1-6)s $(sha256sum < $BENCH/out/g.$e | cut -c1-12) $(stat -c %s $BENCH/out/g.$e) | $(grep -o 'gpu transfers.*' /tmp/g.log | tail -1) | $(grep -o '[0-9]* GPU frame(s) at once.*' /tmp/g.log | head -1)"
      grep -iE 'warn|error|panick|declined' /tmp/g.log | sort | uniq -c | head -5
    done
  done; done;;
cpu-*)
  # Software exports: the conversion moved to the render threads.
  for rep in 1 2 3 4 5; do for p in moving cards; do for b in before gpu; do $R $b cli-$b $p ${1#cpu-}; done; done; done;;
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

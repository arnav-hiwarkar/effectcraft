#!/bin/bash
# What a whole export costs besides its frames.
D=$(dirname "$0"); chmod +x $BENCH/cli-short; cp $BENCH/cli-short $BENCH/cli-base; mkdir -p $BENCH/proj $BENCH/out; C=$BENCH/cli-base; R="timeout 600 python3 $D/run.py"
python3 $D/gen.py $C
F=$(python3 -c 'print(1/30)')
case $1 in
start)
  for i in 1 2 3 4 5; do /usr/bin/env time -f "help %es %Us %MKB" $C --help > /dev/null; /usr/bin/env time -f "info %es %Us %MKB" $C --demo info > /dev/null; done
  for i in 1 2 3 4 5; do for p in demo title moving; do for f in png h264 prores; do $R frame1 cli-base $p $f --start=0 --end=$F; $R frames2 cli-base $p $f --start=0 --end=$(python3 -c 'print(2/30)'); done; done; done
  P=$(ls /usr/lib/linux-*tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1)
  for p in demo title; do S=(--project $BENCH/proj/$p.ecproj --comp Main); [ $p = demo ] && S=(--demo --comp "EffectCraft Intro")
    $P record -q -F 999 -g -e cpu-clock -o $BENCH/p.data $C render "${S[@]}" --start 0 --end $F --out $BENCH/out/one.mp4 --format h264 | tail -1
    $P report -i $BENCH/p.data --children -g none --percent-limit 3 --stdio 2>/dev/null | grep -v '^#' | head -70 > $BENCH/prof-$p.txt
    strace -f -c -o $BENCH/prof-sys-$p.txt $C render "${S[@]}" --start 0 --end $F --out $BENCH/out/one2.mp4 --format h264 | tail -1
  done;;
length)
  for i in 1 2 3; do for p in title moving; do for n in 5 15 30 60 180; do [ $p = moving ] && [ $n = 180 ] && continue; for f in png h264; do $R n$n cli-base $p $f --start=0 --end=$(python3 -c "print($n/30)"); done; done; done; done;;
repeat)
  for i in 1 2 3; do for p in demo title moving; do for f in png h264 prores; do $R run$i cli-base $p $f; done; done; done;;
esac

#!/bin/bash
# Hand-off cost, then whole exports: built-in encoder against a helper that encodes nothing.
export BENCH=/tmp/w EFFECTCRAFT_CONFIG_DIR=/tmp/w/cfg; mkdir -p $BENCH/proj $BENCH/out $BENCH/cfg
T=$PWD/target/release; X=$T/examples
nproc; lscpu | grep 'Model name'; git rev-parse HEAD
$X/null_helper
python3 /tmp/b/bench/gen.py $T/effectcraft-cli
for rep in 1 2 3; do for p in title title4k moving moving4k cards cards4k; do for f in h264 hevc; do for h in - $X/null_helper; do
  k=15000; [[ $p = *4k ]] && k=60000
  o=$BENCH/out/x.mp4; rm -f $o
  [ -f $BENCH/proj/$p.ecproj ] || continue
  r=$(NULL_HELPER_TIME=$BENCH/t /usr/bin/time -f 'wall %e cpu %U+%S rss %MK' $X/hardware_export $h $BENCH/proj/$p.ecproj Main $o $f $k 2>&1 | tr '\n' ' ')
  echo "$rep $p $f $([ $h = - ] && echo built-in || echo null) | $r | helper ms/frame $(cat $BENCH/t 2>/dev/null)"; rm -f $BENCH/t
done; done; done; done

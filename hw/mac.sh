#!/bin/bash
# Whole exports on a Mac: built-in encoder, VideoToolbox helper, helper that encodes nothing.
export BENCH=/tmp/w EFFECTCRAFT_CONFIG_DIR=/tmp/w/cfg; mkdir -p $BENCH/proj $BENCH/out $BENCH/cfg $BENCH/keep
T=$PWD/target/release; X=$T/examples; V=$PWD/helpers/videotoolbox/target/release/effectcraft-helper-videotoolbox
sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu; git rev-parse HEAD
$X/null_helper
python3 /tmp/b/bench/gen.py $T/effectcraft-cli title moving cards title4k cards4k
for rep in 1 2 3; do for p in title moving cards title4k cards4k; do for f in h264 hevc; do for h in builtin vt null; do
  case $h in builtin) e=-;; vt) e=$V;; null) e=$X/null_helper;; esac
  k=15000; [[ $p = *4k ]] && k=60000
  o=$BENCH/out/$p-$h-$f.mp4; rm -f $o
  r=$(/usr/bin/time -l $X/hardware_export $e $BENCH/proj/$p.ecproj Main $o $f $k 2>&1 | grep -v 'signals\|faults\|swaps\|messages\|operations\|context\|instructions\|cycles\|average\|reclaims' | tr -s ' \n' ' ')
  echo "$rep $p $f $h | $r | $(stat -f %z $o 2>/dev/null) bytes"
  [ $rep = 1 ] && [ $h != null ] && [ -f $o ] && mv $o $BENCH/keep/
done; done; done; done
for p in title moving cards; do $T/effectcraft-cli render --project $BENCH/proj/$p.ecproj --comp Main --out $BENCH/keep/$p-ref.mov --format prores --prores 4444xq 2>&1 | tail -1; done
ls -l $BENCH/keep

#!/bin/bash
# Both encoders on the same frames: speed, identical output, and where the time goes.
P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
nproc
# (one thread each: the settings run side by side, base and new of one setting after each other)
one() {
  for r in 1 2; do for e in base new; do echo "$e $1 [$2] $(b/enc-$e in.yuv 1920 1080 ${3:-45} $e.$4 $2)"; done; done
  cmp base.$4 new.$4 && echo "$1 [$2] SAME" || echo "$1 [$2] DIFFERENT"
}
# (quantizers of each codec; VP9 has a quality from 1 to 100)
q() { case $(cat bench/codec) in av1) echo q$2;; vp9) echo q$(( $1 ? 101 - $1 : 100 ));; *) echo qp$1;; esac; }
one $1 "6000 8" 30 b & one $1 "20000 10" 30 c & wait
# alone, with all cores and with one
for t in 4 1; do for r in 1 2; do for e in base new; do echo "$e $1 [20000 8] cores $t $(RAYON_NUM_THREADS=$t b/enc-$e in.yuv 1920 1080 45 $e.t$t 20000 8)"; done; done; done
cmp new.t1 new.t4 && cmp base.t1 new.t4 && echo "$1 cores SAME" || echo "$1 cores DIFFERENT"
one $1 "$(q 22 70) 8" 30 a & one $1 "$(q 32 130) 8" 30 b & one $1 "$(q 4 15) 10 7" 9 c & wait
one $1 "$(q 51 255) 8" 20 a & one $1 "$(q 0 1) 8" 6 b & wait
for e in base new; do
  RAYON_NUM_THREADS=1 $P record -q -F 999 -e cpu-clock -o p.data b/enc-$e in.yuv 1920 1080 45 x.265 20000 8 >/dev/null 2>&1
  echo "== profile $e"; $P report -i p.data --no-children --percent-limit 0.7 --stdio 2>/dev/null | grep -v '^#' | grep -v '^$' | cut -c1-200 | head -34
done

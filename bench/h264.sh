#!/bin/bash
# Both encoders on the same frames: speed, identical output, and where the time goes.
P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
N=300; [ $1 = demo ] && N=150
for q in vbr20000 qp23 qp12; do
  for r in 1 2 3; do for e in base new; do
    echo "$e $1 $q $(b/enc-$e in.yuv 1920 1080 $N $e.h264 balanced $q)"
  done; done
  cmp base.h264 new.h264 && echo "$1 $q SAME" || echo "$1 $q DIFFERENT"
done
for a in "speed vbr20000" "quality vbr20000" "balanced vbr20000 1 0" "balanced vbr6000 4 2 2"; do
  for e in base new; do echo "$e $1 [$a] $(b/enc-$e in.yuv 1920 1080 60 $e.h264 $a)"; done
  cmp base.h264 new.h264 && echo "$1 [$a] SAME" || echo "$1 [$a] DIFFERENT"
done
for e in base new; do
  $P record -q -F 999 -e cpu-clock -o p.data b/enc-$e in.yuv 1920 1080 $N x.h264 >/dev/null 2>&1
  echo "== profile $e"; $P report -i p.data --percent-limit 0.7 --stdio 2>/dev/null | grep -v '^#' | grep -v '^$' | sed 's/rayon::iter::plumbing::bridge_producer_consumer::helper/HELP/' | cut -c1-260 | head -34
done

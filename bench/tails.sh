#!/bin/bash
# tails.sh SCENE: each still and movie format of one scene: time, cores in use, and where the time goes
D=$(dirname "$0"); mkdir -p $BENCH/proj $BENCH/out; p=$1; O=$BENCH/out
python3 $D/gen.py $BENCH/cli-lab >/dev/null
S=(--project $BENCH/proj/$p.ecproj --comp Main); C=Main; [ $p = demo ] && { S=(--demo --comp "EffectCraft Intro"); C="EffectCraft Intro"; }
P=$(ls /usr/lib/linux-tools*/*/perf /usr/lib/linux-*tools*/perf 2>/dev/null | head -1); P=${P:-perf}
export PATH=$PATH:$(ls -d /usr/lib/llvm-*/bin | tail -1)
va=$(readelf -lW $BENCH/cli-lab | awk '/LOAD/ && / R E / {print $2, $3}' | head -1); read -r fo vo <<<"$va"
cat > $BENCH/t.py <<'P'
import sys,time,resource,subprocess
t=time.time(); r=subprocess.run(sys.argv[2:],stdout=subprocess.DEVNULL,stderr=open(sys.argv[1],'w')); w=time.time()-t
u=resource.getrusage(resource.RUSAGE_CHILDREN); print(f'exit {r.returncode} wall {w:.2f} cpu {u.ru_utime+u.ru_stime:.2f} cores {(u.ru_utime+u.ru_stime)/w:.2f} rss {u.ru_maxrss//1024}MB')
P
one() { # NAME args...
  n=$1; shift; echo "#### $p $n"
  for i in 1 2; do rm -rf $O/*; python3 $BENCH/t.py $BENCH/err.txt $BENCH/cli-lab render "$@"; done
  du -sm $O | cut -f1 | sed 's/$/ MB written/'; grep timing $BENCH/err.txt | cut -c1-400; grep ^LAB $BENCH/err.txt | python3 $D/tails.py
  rm -rf $O/*
  $P record -q -F 999 -e cpu-clock -o $BENCH/perf.data setarch -R $BENCH/cli-lab render "$@" >/dev/null 2>&1
  B=$($P script -i $BENCH/perf.data --show-mmap-events 2>/dev/null | grep 'r-xp.*cli-lab' | head -1 | grep -oE '\[0x[0-9a-f]+\(0x[0-9a-f]+\) @ (0x)?[0-9a-f]+' | tr -d '[' | sed -E 's/\(.*@ (0x)?/ 0x/')
  read -r at off <<<"$B"; base=$(printf '0x%x' $((at - off + fo - vo)))
  $P script -i $BENCH/perf.data -F ip 2>/dev/null | sed 's/$/\n/' | python3 $D/lines.py $BENCH/cli-lab $base
}
for f in png jpeg tiff tga; do one $f-rgb "${S[@]}" --out "$O/x_[#####].$f" --format $f; done
one png-rgba "${S[@]}" --out "$O/x_[#####].png" --format png --channels rgba
one png-alpha "${S[@]}" --out "$O/x_[#####].png" --format png --channels alpha
src=(--project $BENCH/proj/$p.ecproj); [ $p = demo ] && src=(--demo)
for f in png tiff; do
  $BENCH/cli-lab "${src[@]}" run renderQueue.add "{\"comp\":\"$C\",\"output\":\"$O/x_[#####].$f\",\"format\":\"$f\",\"channels\":\"rgba\",\"alphaMode\":\"premultiplied\"}" --save-as $BENCH/pre-$f.ecproj 2>&1 | tail -2 | cut -c1-300
  one $f-premultiplied --project $BENCH/pre-$f.ecproj --queue
done
for q in proxy standard hq; do one prores-$q "${S[@]}" --out $O/x.mov --format prores --prores $q; done
one prores-4444-rgba "${S[@]}" --out $O/x.mov --format prores --prores 4444 --channels rgba
one webm "${S[@]}" --out $O/x.webm --format webm
one webm-rgba "${S[@]}" --out $O/x.webm --format webm --channels rgba

#!/bin/bash
# H.264 as it is (LAB=0) and with what rests left alone: time by how much changed, what rests, stages, the same bytes, functions
set -eu
s=$1
bytes=$(stat -c %s "$s.yuv")
(( bytes > 0 && bytes % 3110400 == 0 )) || exit 1
case "$s" in
    title) n=180 ;; cards) n=90 ;; demo) n=300 ;; moving) n=60 ;; *) exit 1 ;;
esac
[[ $bytes == $((n * 3110400)) ]] && [[ $(find b/f -name '*.png' | wc -l) == "$n" ]] || exit 1
echo "scene=$s run=$GITHUB_RUN_ID attempt=$GITHUB_RUN_ATTEMPT head=$GITHUB_SHA"
sha256sum patches/lab.patch
nproc
for r in 20000 4000 20; do
    for i in 1 2 3 4 5; do
        order=(0 "")
        if (( i % 2 == 0 )); then order=("" 0); fi
        for l in "${order[@]}"; do
            LAB=$l QPS=1 ./lab "$s.yuv" 1920 1080 "$n" "$r" "o$l.h264"
        done
        cmp o0.h264 o.h264
        if (( i == 1 )); then
            cp o.h264 reference.h264
            ffmpeg -nostdin -y -v error -xerror -err_detect explode -i o.h264 -fps_mode passthrough -f framehash -hash sha256 frames.txt
            [[ $(grep -c '^0,' frames.txt) == "$n" ]]
        else
            cmp reference.h264 o.h264
        fi
        echo "$r pair $i: the same bytes"
    done
    echo "$r: decoded successfully"
done
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
for l in 0 ""; do echo "perf [$l]"; LAB=$l perf record -q -F 1999 -o p.data ./lab $s.yuv 1920 1080 $n 20000 >/dev/null
perf report -i p.data --no-children --stdio -F overhead,symbol 2>/dev/null | grep -v '^#' | grep . | cut -c1-130 | head -24; done

#!/bin/bash
# Lab workflow inputs are 1080p yuv420p. A separate invocation can supply
# SCENE WIDTH HEIGHT [hevc|hevc10] with a matching SCENE.yuv.
set -euo pipefail
export LC_ALL=C
unset RECON LAB
scene=${1:?scene}
width=${2:-1920}
height=${3:-1080}
codec=${4:-hevc}
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
nproc

frame_count() {
    local size stride
    size=$(stat -c %s "$1")
    stride=$(($2 * $3 * 3 / 2))
    if [[ $4 == hevc10 ]]; then stride=$((stride * 2)); fi
    if (( size == 0 || size % stride != 0 )); then
        echo "Incomplete or empty raw input $1" >&2
        return 1
    fi
    echo $((size / stride))
}

compare() {
    local name=$1 file=$2 w=$3 h=$4 enc=$5 pixel=yuv420p count rate mode run
    count=$(frame_count "$file" "$w" "$h" "$enc")
    if [[ $enc == hevc10 ]]; then pixel=yuv420p10le; fi
    echo "Input $name $w x $h $pixel $count pictures"
    for rate in 20000 22 32; do
        # Reverse the order on the second pair. First pair also captures raw
        # reconstruction outside the timer. Only report fully verified pairs.
        run=0
        for mode in base S S base base S S base base S; do
            run=$((run + 1))
            if (( run <= 2 )); then export RECON="$work/rec"; else unset RECON; fi
            LAB=$mode ./lab "$enc" "$file" "$w" "$h" "$count" "$rate" "$work/out.hevc" | tee "$work/$run.log"
            if (( run == 1 )); then
                cp "$work/out.hevc" "$work/base.hevc"
            else
                cmp "$work/base.hevc" "$work/out.hevc"
            fi
            if (( run <= 2 )); then
                [[ $(stat -c %s "$work/rec") == $(stat -c %s "$file") ]]
                ffmpeg -nostdin -v error -xerror -err_detect explode -i "$work/out.hevc" -fps_mode passthrough -pix_fmt "$pixel" -f rawvideo - | cmp "$work/rec" -
                rm "$work/rec"
            fi
        done
        awk -v scene="$name" -v r="$rate" -v codec="$enc" '
            $1 == codec && $2 == r && $5 == "ms," { time[++n]=$4 }
            END {
                if (n != 10) exit 1
                for (i=1; i<=n; i++) if (time[i] <= 0) exit 1
                printf "HINT %s %d",scene,r
                for (i=1; i<=n; i++) printf " %.3f",time[i]
                print ""
            }' "$work"/{1,2,3,4}.log
    done
}

if (( $# == 1 )); then
    frames=$(frame_count "$scene.yuv" 1920 1080 hevc)
    for c in h264 h264-p vp9 av1; do ./lab "$c" "$scene.yuv" 1920 1080 "$frames" 20000; done
fi
compare "$scene" "$scene.yuv" "$width" "$height" "$codec"
if (( $# == 1 )); then
    case "$scene" in
        title)
            # Same 1.2–3.2 second interval as the original still census.
            dd if=title.yuv of="$work/hold.yuv" bs=3110400 skip=36 count=60 status=none
            [[ $(frame_count "$work/hold.yuv" 1920 1080 hevc) == 60 ]]
            compare hold "$work/hold.yuv" 1920 1080 hevc
            ;;
        moving)
            # Stress the miss path by inverting every other picture.
            ffmpeg -nostdin -v error -f rawvideo -s 1920x1080 -pix_fmt yuv420p -r 30 -i moving.yuv \
                -vf "negate=enable='mod(n,2)'" -f rawvideo "$work/dense.yuv"
            compare dense "$work/dense.yuv" 1920 1080 hevc
            ;;
        cards)
            # An original ten-bit ramp, odd chroma dimensions and single-level edits.
            ffmpeg -nostdin -v error -f lavfi \
                -i "nullsrc=s=322x182:r=30,format=yuv420p10le,geq=lum='64+mod(X*3+Y+floor(N/8),877)':cb=514:cr=513" \
                -frames:v 24 -f rawvideo "$work/ramp.yuv"
            compare ramp10 "$work/ramp.yuv" 322 182 hevc10
            ;;
    esac
fi

#!/usr/bin/env bash
# Run after hevc_parallel --intra with the output directory as the argument.
set -euo pipefail
cd "$1"
decode() {
    ffmpeg -nostdin -v error -xerror -err_detect explode -threads 1 -i "$1" \
        -threads 1 -fps_mode passthrough -f rawvideo -
}
check_proxy() {
    local name=$1 width=$2 height=$3 i cx cy start
    local size=$((width * height * 3 / 2))
    local video="$name.hevc"
    local fields=width,height,pix_fmt,color_range,color_space,color_transfer,color_primaries
    test "$(ffprobe -v error -show_entries stream="$fields" -of csv=p=0 "$video")" = \
        "$width,$height,yuv420p,tv,bt709,bt709,bt709"
    decode "$video" > "$name.yuv"
    test "$(stat -c %s "$name.yuv")" -eq "$((6 * size))"
    for i in {0..5}; do
        # A fresh decoder for every access unit, including those produced with OWF.
        decode "$name-$i.hevc" > "$name-single.yuv"
        test "$(stat -c %s "$name-single.yuv")" -eq "$size"
        start=$((i * size))
        cmp -n "$size" "$name-single.yuv" "$name.yuv" 0 "$start"
        cx=$((width / 2 + 24 * i - 60))
        cy=$((height / 2 + 16 * i - 40))
        test "$(od -An -tu1 -j "$cx" -N1 "$name-single.yuv")" -gt 150
        test "$(od -An -tu1 -j "$((cy * width))" -N1 "$name-single.yuv")" -gt 150
        test "$(od -An -tu1 -j "$((cx + 24))" -N1 "$name-single.yuv")" -lt 100
    done
    echo "$name passed format, order and independent decode checks"
}
check_proxy serial 320 192
check_proxy overlap 1026 514
check_proxy proxy4k 3840 2160

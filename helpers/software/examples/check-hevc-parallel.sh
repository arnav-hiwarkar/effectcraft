#!/usr/bin/env bash
# Run after hevc_parallel, using the output directory as the only argument.
set -euo pipefail
cd "$1"
check_layout() {
    local name=$1 width=$2 height=$3 columns=$4 rows=$5
    local size=$((width * height * 3 / 2)) tiled=0
    if ((columns > 1)); then tiled=1; fi
    ffmpeg -nostdin -i "$name.hevc" -c:v copy -bsf:v trace_headers -f null - 2>"$name.trace"
    check_field() {
        local field=$1 expected=$2
        awk -v key="$field" -v wanted="$expected" '
            # A higher sublayer may supply the inferred values for lower
            # sublayers. Check every index actually present in the stream.
            { gsub(/\[[0-9]+\]/, "") }
            index($0, " " key " ") { seen++; if ($NF != wanted) exit 1 }
            END { if (!seen) exit 1 }' "$name.trace" || {
            echo "Incorrect or absent $field in $name" >&2
            grep -F "$field" "$name.trace" >&2 || true
            return 1
        }
    }
    # A zero grid is the unforced anchor. Only the two explicit recipes
    # promise a particular PPS layout.
    if ((columns)); then
        check_field tiles_enabled_flag "$tiled"
        check_field entropy_coding_sync_enabled_flag "$((1 - tiled))"
    fi
    if [[ "$name" == *-screen ]]; then
        # Check the actual PPS even if the program accepted the flag.
        check_field transform_skip_enabled_flag 1
    fi
    check_field sps_max_num_reorder_pics 0
    if ((tiled)); then
        check_field num_tile_columns_minus1 "$((columns - 1))"
        check_field num_tile_rows_minus1 "$((rows - 1))"
        check_field uniform_spacing_flag 1
    fi
    for part in "$name" "$name-tail"; do
        ffmpeg -nostdin -v error -xerror -err_detect explode -i "$part.hevc" -pix_fmt yuv420p -fps_mode passthrough -f rawvideo "$part.yuv"
    done
    test "$(stat -c %s "$name.yuv")" -eq "$((6 * size))"
    test "$(stat -c %s "$name-tail.yuv")" -eq "$((2 * size))"
    tail -c "$((2 * size))" "$name.yuv" | cmp - "$name-tail.yuv"
}
if (($# == 6)); then
    check_layout "${@:2}"
    exit
fi
check_cross() {
    local name=$1 width=$2 height=$3
    local size=$((width * height * 3 / 2))
    check_layout "$@"
    # Distinct motion in each frame catches reordered or repeated pictures.
    for i in {0..5}; do
        local cx=$((width / 2 + 24 * i - 60)) cy=$((height / 2 + 16 * i - 40))
        local start=$((i * size))
        test "$(od -An -tu1 -j "$((start + cx))" -N1 "$name.yuv")" -gt 150
        test "$(od -An -tu1 -j "$((start + cy * width))" -N1 "$name.yuv")" -gt 150
        test "$(od -An -tu1 -j "$((start + cx + 24))" -N1 "$name.yuv")" -lt 100
    done
    echo "$name passed layout, decode, motion and fresh IDR checks"
}
check_cross narrow 258 194 0 0
check_cross wpp 1026 514 1 1
check_cross wide 1024 256 2 1
check_cross grid 1026 514 2 2
check_cross uhd 3840 2160 4 2

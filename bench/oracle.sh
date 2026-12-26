#!/bin/bash
# One isolated pair from the fork root. The trusted build must supply
# oracle.receipt with the actual app HEAD, actual library HEAD (one per
# line), then sha256sum patches/lab.patch patches/hevc-oracle.patch lab
# in application order. Never synthesize that receipt at measurement time.
set -euo pipefail
if [[ $# != 8 || ! $1 =~ ^(ab|ba)$ || ! $2 =~ ^hevc(10)?$ || ! ${RAYON_NUM_THREADS:-} =~ ^[1-9][0-9]*$ ]]; then
    echo 'Set RAYON_NUM_THREADS and supply ab|ba hevc|hevc10 INPUT W H FRAMES RATE NEW_DIR' >&2
    exit 2
fi
head=$(git rev-parse HEAD)
pin=a754ce614e68eaa6f767c8ede383085666f89264
base=ea33d01a50998695a9a81f27ffabb8ac223080cc7b166ff024c4a465031b3318
delta=a7a2b27d8376074736bdcf80d886ad3930decf116dbc0bb855d44cfa4e455281
sums=$(sha256sum patches/lab.patch patches/hevc-oracle.patch lab)
if [[ $sums != "$base  patches/lab.patch"$'\n'"$delta  patches/hevc-oracle.patch"$'\n'* ]] ||
    ! printf '%s\n' "$head" "$pin" "$sums" | cmp -s - oracle.receipt; then
    echo 'Missing or mismatched HEVC oracle build lineage' >&2
    exit 1
fi
cat oracle.receipt
input=$(sha256sum -- "$3")
printf '%s\n' "$input"
echo "Requested Rayon workers $RAYON_NUM_THREADS"
mkdir -- "$8"
log=$(LAB="oracle-$1" RECON="$8/recon.yuv" ./lab "$2" "$3" "$4" "$5" "$6" "$7" "$8/out.hevc")
after=$(sha256sum -- "$3")
if [[ $input != "$after" || ${log##*$'\n'} != "ORACLE $2 oracle-$1 "* ]]; then
    echo 'Changed input or missing HEVC oracle result' >&2
    exit 1
fi
printf '%s\n' "$log"

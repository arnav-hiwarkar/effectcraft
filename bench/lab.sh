#!/bin/bash
# Time per picture by how much of it changed: four encoders as they are, then HEVC with blocks at rest
s=$1; n=$(($(stat -c %s $s.yuv)/3110400)); nproc
for c in h264 hevc vp9 av1; do ./lab $c $s.yuv 1920 1080 $n 20000; done
# B: by blocks only, without the shortcut for whole pictures
for r in 20000 22 32; do for l in "" S NS BS "" S; do LAB=$l ./lab hevc $s.yuv 1920 1080 $n $r $s-$r-$l.hevc; done
for l in "" S NS; do
echo "ffmpeg $r [$l] errors: $(ffmpeg -v error -i $s-$r-$l.hevc -f null - 2>&1 | wc -l) $(ffmpeg -v info -i $s-$r-$l.hevc -f rawvideo -s 1920x1080 -r 30 -pix_fmt yuv420p -i $s.yuv -lavfi psnr -f null - 2>&1 | grep -o 'PSNR.*')"; done; done

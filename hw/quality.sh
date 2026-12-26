#!/bin/bash
# Decode every frame with another decoder and compare with a ProRes 4444 XQ render of the same comp.
cd $1
for v in *-builtin-*.mp4 *-vt-*.mp4; do
  p=${v%%-*}
  e=$(ffmpeg -v error -i $v -f null - 2>&1 | head -2 | tr '\n' ' ')
  i=$(ffprobe -v error -count_frames -select_streams v -show_entries stream=codec_name,profile,level,has_b_frames,width,height,pix_fmt,color_space,color_primaries,color_transfer,color_range,r_frame_rate,nb_read_frames,bit_rate -of csv=p=0 $v)
  q=-; [ -f $p-ref.mov ] && q=$(ffmpeg -v info -i $v -i $p-ref.mov -lavfi '[1:v]format=yuv420p[r];[0:v]format=yuv420p[d];[d][r]psnr' -f null - 2>&1 | grep -o 'PSNR.*')
  echo "$v | $(stat -c %s $v) bytes | $i | decode errors: ${e:-none} | $q"
done

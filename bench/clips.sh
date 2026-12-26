#!/bin/bash
# Footage for the scenes: moving detail with light grain, as cameras give (made here, nothing downloaded).
C=$BENCH/clips; mkdir -p $C; Q="ffmpeg -v error -y"
$Q -f lavfi -i "mandelbrot=size=1920x1080:rate=30:start_scale=2:end_scale=0.4:end_pts=150,format=yuv420p,noise=alls=5:allf=t" -t 4.2 -c:v libx264 -preset ultrafast -qp 0 -pix_fmt yuv420p $C/master.mkv &
$Q -f lavfi -i "gradients=size=1920x1080:rate=30:speed=0.02:n=5:c0=0x203050:c1=0xd0a070:c2=0x508060:c3=0xf0e8d8:c4=0x402020:seed=7,format=yuv420p,noise=alls=4:allf=t" -t 4.2 -c:v libx264 -preset ultrafast -qp 0 -pix_fmt yuv420p $C/master2.mkv & wait
T="-color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv"
$Q -i $C/master.mkv -c:v libx264 -preset medium -crf 20 -g 60 -bf 2 -pix_fmt yuv420p $T $C/a.mp4
$Q -i $C/master2.mkv -c:v libx264 -preset medium -crf 20 -g 60 -bf 2 -pix_fmt yuv420p $T $C/b.mp4
$Q -i $C/master.mkv -c:v prores_ks -profile:v 3 -pix_fmt yuv422p10le $T $C/a.mov
$Q -i $C/master.mkv -t 2.2 -vf scale=3840:2160 -c:v libx264 -preset veryfast -crf 20 -g 60 -bf 2 -pix_fmt yuv420p $T $C/a4k.mp4
$Q -i $C/master.mkv -c:v libx265 -preset fast -crf 22 -x265-params log-level=error:keyint=60 -pix_fmt yuv420p10le -tag:v hvc1 $T $C/a10.mp4
rm $C/master*.mkv; ls -l $C

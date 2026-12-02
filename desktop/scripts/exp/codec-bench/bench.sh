#!/usr/bin/env bash
# M3 设计小实验（SPEC-RS §18.12）：类屏幕 1080p 画面下 VP8 / H.264 的编码、解码耗时。
# 依赖：ffmpeg（带 libvpx、libx264、videotoolbox）、python3 + Pillow。在临时目录里跑：
#   bash desktop/scripts/exp/codec-bench/bench.sh /tmp/codec-bench
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:?用法：bench.sh <输出目录>}"
mkdir -p "$OUT" && cd "$OUT"
N=300
python3 "$HERE/gen.py" $N | ffmpeg -hide_banner -loglevel error -y -f rawvideo -pix_fmt rgb24 -s 1920x1080 -r 60 -i - -pix_fmt yuv420p -c:v rawvideo src.nut
per() { awk -v n=$N '{ for (i=1;i<=NF;i++) if ($i ~ /^rtime=/) { sub("rtime=","",$i); sub("s","",$i); printf "%.2f ms/帧", $i*1000/n } }'; }
enc() { local name=$1 out=$2; shift 2; printf '%-12s 编码 ' "$name"; ffmpeg -hide_banner -benchmark -y -i src.nut -an "$@" "$out" 2>&1 | grep 'bench: utime' | per; echo "  $(stat -f %z "$out" 2>/dev/null || stat -c %s "$out") 字节"; }
dec() { local name=$1; shift; printf '%-12s 解码 ' "$name"; ffmpeg -hide_banner -benchmark "$@" -f null - 2>&1 | grep 'bench: utime' | per; echo; }
enc vp8 vp8.webm -c:v libvpx -deadline realtime -cpu-used -6 -threads 1 -b:v 5M -lag-in-frames 0 -error-resilient 1 -auto-alt-ref 0
enc x264 x264.mp4 -c:v libx264 -preset ultrafast -tune zerolatency -profile:v baseline -threads 1 -b:v 5M -g 100000
if ffmpeg -hide_banner -encoders 2>/dev/null | grep -q h264_videotoolbox; then
  enc vt vt.mp4 -c:v h264_videotoolbox -realtime 1 -profile:v baseline -b:v 5M -g 100000
fi
dec libvpx-t1 -threads 1 -c:v libvpx -i vp8.webm
dec libvpx-t2 -threads 2 -c:v libvpx -i vp8.webm
dec ffvp8-t1 -threads 1 -c:v vp8 -i vp8.webm
dec h264sw-t1 -threads 1 -i x264.mp4
if ffmpeg -hide_banner -hwaccels 2>/dev/null | grep -q videotoolbox; then
  dec h264-vt -hwaccel videotoolbox -hwaccel_output_format videotoolbox_vld -i x264.mp4
fi

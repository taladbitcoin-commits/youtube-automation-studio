#!/usr/bin/env bash
set -euo pipefail
mkdir -p studio_data bench_results

# ซีนที่ 1: ภาพสีน้ำเงิน + เสียง 440Hz (1280x720)
ffmpeg -y -f lavfi -i "color=c=blue:s=1280x720:d=2" \
       -f lavfi -i "sine=frequency=440:duration=2" \
       -c:v libx264 -pix_fmt yuv420p -c:a aac studio_data/s1.mp4

# ซีนที่ 2: ภาพสีเขียว + ไม่มีเสียง (แนวตั้ง 720x1280)
ffmpeg -y -f lavfi -i "color=c=green:s=720x1280:d=2" \
       -c:v libx264 -pix_fmt yuv420p -an studio_data/s2.mp4

echo "Fixtures ready in studio_data/"

#!/bin/bash
# 构建 Flux Music 内置的裁剪版静态 FFmpeg（x86_64）。
#
# 只保留官方 App 服务端转码需要的音频能力，产物约 3.4MB。
# 用法：deploy/fnos/build_ffmpeg.sh [输出路径]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${1:-${ROOT}/dist/fnos/ffmpeg-static-x86}"
VERSION="4.4.2"
WORK="/tmp/flux-ffmpeg-build"
SRC="${WORK}/ffmpeg-${VERSION}"

mkdir -p "${WORK}"
if [ ! -f "${WORK}/ffmpeg-${VERSION}.tar.xz" ]; then
    curl -L --fail "https://ffmpeg.org/releases/ffmpeg-${VERSION}.tar.xz" \
        -o "${WORK}/ffmpeg-${VERSION}.tar.xz"
fi
rm -rf "${SRC}"
tar -xf "${WORK}/ffmpeg-${VERSION}.tar.xz" -C "${WORK}"

cd "${SRC}"
./configure \
    --prefix="${WORK}/out" \
    --disable-everything \
    --disable-autodetect \
    --disable-doc \
    --disable-debug \
    --disable-network \
    --disable-x86asm \
    --enable-small \
    --enable-static \
    --disable-shared \
    --enable-ffmpeg \
    --disable-ffplay \
    --disable-ffprobe \
    --enable-protocol=file,pipe \
    --enable-demuxer=flac,mp3,mov,wav,ape,ogg,aac,dsf \
    --enable-decoder=flac,mp3,aac,alac,ape,opus,vorbis,wavpack,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le \
    --enable-parser=flac,mpegaudio,aac,vorbis,opus \
    --enable-encoder=aac \
    --enable-muxer=hls,mp4,mov \
    --enable-filter=aresample \
    --extra-cflags="-O2 -fPIC" \
    --extra-ldflags="-static"

make -j"$(nproc)"
strip -s ffmpeg

mkdir -p "$(dirname "${OUT}")"
cp ffmpeg "${OUT}"
chmod 755 "${OUT}"
file "${OUT}"
"${OUT}" -hide_banner -h muxer=hls | head -1
echo "built: ${OUT}"

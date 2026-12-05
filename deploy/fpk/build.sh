#!/usr/bin/env bash
# Build a Docker-based fnOS FPK package.
#
# Usage:
#   ./deploy/fpk/build.sh [amd64|arm64] [version]
#
# Requirements: docker with buildx support, tar, gzip.
# The resulting package is written to dist/.
set -euo pipefail

ARCH="${1:-amd64}"
VERSION="${2:-1.0.0}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PKG="$ROOT/deploy/fpk"
BUILD="$PKG/build"
DIST="$ROOT/dist"
IMAGE="flux-music:${VERSION}"

case "$ARCH" in
  amd64) PLATFORM="linux/amd64" ;;
  arm64) PLATFORM="linux/arm64" ;;
  *) echo "unsupported arch: $ARCH (use amd64 or arm64)" >&2; exit 2 ;;
esac

mkdir -p "$BUILD" "$DIST"
rm -rf "$BUILD"/*
cp -a "$PKG/manifest" "$PKG/ICON.PNG" "$PKG/ICON_256.PNG" "$BUILD/"
cp -a "$PKG/config" "$PKG/cmd" "$BUILD/"
chmod +x "$BUILD"/cmd/*

docker buildx build \
  --platform "$PLATFORM" \
  -t "$IMAGE" \
  -f "$ROOT/deploy/docker/Dockerfile" \
  --load \
  "$ROOT"

docker save "$IMAGE" -o "$BUILD/image.tar"

OUT="$DIST/music-downloader_${VERSION}_${ARCH}.fpk"
tar -C "$BUILD" -czf "$OUT" .
echo "built $OUT"

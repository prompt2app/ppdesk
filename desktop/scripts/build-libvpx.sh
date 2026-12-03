#!/usr/bin/env bash
# 编译只含 VP8 解码器的 libvpx 静态库（BSD-3，SPEC-RS §18.12），供 ppdesk-viewer 的 vp8 特性链接。
# 产物：desktop/target/libvpx/<版本>-<目标>/{include,lib/libvpx.a}（build.rs 默认找这里）；
# 设了 PPDESK_LIBVPX_DIR 时装到那里（build.rs 也优先找它，CI 用来缓存）。
# 用法：bash desktop/scripts/build-libvpx.sh [目标三元组，默认本机]
# 源码包固定版本并校验 sha256；只编 VP8 解码（不编 VP9、VP8 编码器、示例、工具、文档、单测）。
# --size-limit：libvpx 自己拒绝超过 8192×8192 的帧（防恶意对端发 16383×16383 的关键帧让控制端分配数 GB；
# Rust 侧解码前也按 8192 / 面积 8192×4352 检查帧头，见 ppdesk-viewer decode::size_ok，Windows 的 vcpkg 版靠这一层）。
set -euo pipefail
VER=1.17.0
SHA256=1020f184046187baa2985dbde38e0691f49c44088bca7a1842b0236c6081dc0a
URL="https://github.com/webmproject/libvpx/archive/refs/tags/v${VER}.tar.gz"

DESKTOP="$(cd "$(dirname "$0")/.." && pwd)"
TARGET="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
OUT="${PPDESK_LIBVPX_DIR:-$DESKTOP/target/libvpx/${VER}-${TARGET}}"
if [ -f "$OUT/lib/libvpx.a" ]; then
  echo "已存在：${OUT}"
  exit 0
fi
case "$TARGET" in
  aarch64-apple-darwin) VPX_TARGET=arm64-darwin20-gcc ;;
  x86_64-apple-darwin) VPX_TARGET=x86_64-darwin20-gcc ;;
  *) echo "暂不支持的目标 $TARGET（Windows 用 vcpkg 的 libvpx，见 SPEC-RS §18.12）" >&2; exit 1 ;;
esac
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
echo "下载 libvpx ${VER}"
curl -fsSL -o "$WORK/src.tar.gz" "$URL"
echo "${SHA256}  $WORK/src.tar.gz" | shasum -a 256 -c -
tar xzf "$WORK/src.tar.gz" -C "$WORK"
cd "$WORK/libvpx-${VER}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
./configure --target="$VPX_TARGET" --prefix="$OUT" \
  --disable-vp9 --disable-vp8-encoder --enable-vp8-decoder --enable-realtime-only --size-limit=8192x8192 \
  --disable-examples --disable-tools --disable-docs --disable-unit-tests \
  --disable-install-bins --disable-install-docs --disable-install-srcs --enable-pic \
  --extra-cflags="-mmacosx-version-min=${MACOSX_DEPLOYMENT_TARGET}" > "$WORK/configure.log" || { cat "$WORK/configure.log"; exit 1; }
make -j"$(sysctl -n hw.ncpu 2>/dev/null || echo 4)" > "$WORK/make.log" 2>&1 || { tail -50 "$WORK/make.log"; exit 1; }
make install > /dev/null
cp LICENSE PATENTS "$OUT/" 2>/dev/null || true
echo "完成：${OUT}（$(du -h "$OUT/lib/libvpx.a" | cut -f1)）"

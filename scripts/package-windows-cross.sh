#!/usr/bin/env bash
# 在 Linux 上交叉编译并打包 Windows x64 portable（给 Win11 x64 用）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

TARGET="x86_64-pc-windows-gnu"
APP="m3u8-player"
PKG="m3u8-player-win64-portable"
DIST="$ROOT/dist"
OUT="$DIST/$PKG"
SKIP_BUILD="${SKIP_BUILD:-0}"

FFMPEG_NAME="${FFMPEG_NAME:-ffmpeg-n9.1-34-g0cad0744d7-win64-lgpl-shared-9.1}"
FFMPEG_DIR="${FFMPEG_DIR:-$ROOT/vendor/ffmpeg/$FFMPEG_NAME}"
FFMPEG_URL_PINNED="https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2025-11-30-13-10/${FFMPEG_NAME}.zip"
FFMPEG_URL_LATEST="https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.1-latest-win64-lgpl-shared-9.1.zip"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "本脚本在 Linux 上交叉打包 Windows。Windows 本机请用 scripts/package-windows.ps1。" >&2
  exit 1
fi

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "缺少命令: $1" >&2
    exit 1
  }
}

need_cmd cargo
need_cmd rustup
need_cmd curl
need_cmd unzip
need_cmd zip
need_cmd x86_64-w64-mingw32-gcc

ensure_ffmpeg() {
  if [[ -d "$FFMPEG_DIR/bin" && -d "$FFMPEG_DIR/lib" ]]; then
    echo "FFmpeg: $FFMPEG_DIR"
    return
  fi
  mkdir -p "$ROOT/vendor/ffmpeg"
  local zip="$ROOT/vendor/ffmpeg-win64-lgpl.zip"
  if [[ ! -f "$zip" ]]; then
    echo "下载 FFmpeg win64 LGPL shared ..."
    curl -fL --retry 3 -o "$zip" "$FFMPEG_URL_PINNED" || curl -fL --retry 3 -o "$zip" "$FFMPEG_URL_LATEST"
  fi
  local extract="$ROOT/vendor/_ffmpeg_win64_extract"
  rm -rf "$extract"
  mkdir -p "$extract"
  unzip -q "$zip" -d "$extract"
  local inner
  inner="$(find "$extract" -mindepth 1 -maxdepth 1 -type d | head -1)"
  [[ -n "$inner" ]] || {
    echo "FFmpeg zip 内容异常" >&2
    exit 1
  }
  rm -rf "$FFMPEG_DIR"
  mv "$inner" "$FFMPEG_DIR"
  rm -rf "$extract"
  echo "FFmpeg ready: $FFMPEG_DIR"
}

ensure_ffmpeg
rustup target add "$TARGET" >/dev/null

# gpui-pre-d3d11：Linux host 上做 Windows release 必须提供预编译 .cso
SHADERS_DIR="${GPUI_SHADERS_DIR:-$ROOT/vendor/gpui-d3d11-shaders}"
if [[ ! -d "$SHADERS_DIR" ]] || ! compgen -G "$SHADERS_DIR"/*.cso >/dev/null; then
  echo "缺少 GPUI D3D11 shaders（$SHADERS_DIR）。正在生成 ..."
  chmod +x "$ROOT/scripts/prepare-gpui-shaders.sh"
  "$ROOT/scripts/prepare-gpui-shaders.sh" "$SHADERS_DIR"
fi
export GPUI_SHADERS_DIR="$SHADERS_DIR"
echo "GPUI_SHADERS_DIR=$GPUI_SHADERS_DIR"

export FFMPEG_DIR
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_PATH="$FFMPEG_DIR/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
# bindgen：mingw 系统头 + 仓库 shim（d3d12video.h 等）+ FFmpeg 头
# 不改写仓库 .cargo/config.toml，避免冲掉 Linux 本机配置
MINGW_INC="$(dirname "$(x86_64-w64-mingw32-gcc -print-file-name=include)")"
# Debian/Ubuntu：头文件常在 /usr/share/mingw-w64/include 或 /usr/x86_64-w64-mingw32/include
for cand in /usr/x86_64-w64-mingw32/include /usr/share/mingw-w64/include "$MINGW_INC"; do
  if [[ -d "$cand" ]]; then
    MINGW_INC="$cand"
    break
  fi
done
export BINDGEN_EXTRA_CLANG_ARGS="--target=x86_64-w64-mingw32 -I${ROOT}/vendor/clang-shim -I${ROOT}/vendor/mingw-shim -I${MINGW_INC} -I${FFMPEG_DIR}/include"

TARGET_DIR="$(cargo metadata --no-deps --format-version 1 | python3 -c "import sys,json; print(json.load(sys.stdin)['target_directory'])")"
EXE="$TARGET_DIR/$TARGET/release/$APP.exe"

if [[ "$SKIP_BUILD" != "1" ]]; then
  echo "[1/4] cargo build --release --target $TARGET ..."
  cargo build --release --target "$TARGET" \
    --config "target.${TARGET}.linker=\"x86_64-w64-mingw32-gcc\"" \
    --config "target.${TARGET}.ar=\"x86_64-w64-mingw32-gcc-ar\""
fi

[[ -f "$EXE" ]] || {
  echo "未找到 exe: $EXE" >&2
  exit 1
}

NEED_DLLS=(
  avcodec-63.dll
  avformat-63.dll
  avutil-61.dll
  swresample-7.dll
  swscale-10.dll
)

echo "[2/4] 组装 $OUT"
rm -rf "$OUT"
mkdir -p "$OUT"
cp -a "$EXE" "$OUT/$APP.exe"
# mingw 运行时 DLL（若动态链接）
for runtime in libgcc_s_seh-1.dll libstdc++-6.dll libwinpthread-1.dll; do
  dll="$(x86_64-w64-mingw32-gcc -print-file-name="$runtime" 2>/dev/null || true)"
  if [[ -n "$dll" && -f "$dll" && "$dll" != "$runtime" ]]; then
    cp -aL "$dll" "$OUT/"
  fi
done

missed=()
for d in "${NEED_DLLS[@]}"; do
  if [[ -f "$FFMPEG_DIR/bin/$d" ]]; then
    cp -aL "$FFMPEG_DIR/bin/$d" "$OUT/"
  else
    missed+=("$d")
  fi
done
if ((${#missed[@]})); then
  echo "缺少 FFmpeg DLL: ${missed[*]}" >&2
  exit 1
fi

[[ -f "$FFMPEG_DIR/LICENSE.txt" ]] && cp -a "$FFMPEG_DIR/LICENSE.txt" "$OUT/FFmpeg-LICENSE.txt"
[[ -f "$ROOT/LICENSE" ]] && cp -a "$ROOT/LICENSE" "$OUT/LICENSE.txt"

cat >"$OUT/README.txt" <<EOF
M3U8 Player (Windows 64-bit portable)
=====================================
双击 m3u8-player.exe 直接运行。

包含：主程序 + FFmpeg LGPL 动态库（avcodec/avformat/avutil/swscale/swresample）。
要求：Windows 10/11 x64。

由 Linux 交叉编译生成（x86_64-pc-windows-gnu）。

许可：见 LICENSE.txt 与 FFmpeg-LICENSE.txt。
EOF

echo "[3/4] 压缩 zip"
mkdir -p "$DIST"
ZIP="$DIST/$PKG.zip"
rm -f "$ZIP"
(
  cd "$DIST"
  zip -qr "$PKG.zip" "$PKG"
)

echo "[4/4] 完成"
ls -lh "$OUT"
echo
echo "目录: $OUT"
echo "压缩: $ZIP"

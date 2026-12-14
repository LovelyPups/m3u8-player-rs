#!/usr/bin/env bash
# 打包 Linux x86_64 可分发目录 + tar.gz（动态链接系统/自带 FFmpeg .so）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

APP="m3u8-player"
PKG="m3u8-player-linux64"
DIST="$ROOT/dist"
OUT="$DIST/$PKG"
SKIP_BUILD="${SKIP_BUILD:-0}"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "请在 Linux 上运行本脚本。" >&2
  exit 1
fi

if [[ "$SKIP_BUILD" != "1" ]]; then
  echo "[1/4] cargo build --release ..."
  cargo build --release
fi

BIN="$ROOT/target/release/$APP"
if [[ ! -x "$BIN" ]]; then
  echo "未找到 release 二进制: $BIN" >&2
  exit 1
fi

echo "[2/4] 组装 $OUT"
rm -rf "$OUT"
mkdir -p "$OUT/lib"
cp -a "$BIN" "$OUT/$APP"
cp -a "$ROOT/LICENSE" "$OUT/LICENSE.txt" 2>/dev/null || true

# 收集可执行文件直接依赖的 libav*/libsw*（若链到系统路径）
mapfile -t AV_LIBS < <(ldd "$BIN" | awk '/lib(av|sw)/ { print $3 }' | grep -E '^/' || true)
for so in "${AV_LIBS[@]:-}"; do
  [[ -n "$so" && -f "$so" ]] || continue
  cp -aL "$so" "$OUT/lib/"
done

# 若设置了 FFMPEG_DIR，优先从其 lib 复制
if [[ -n "${FFMPEG_DIR:-}" && -d "$FFMPEG_DIR/lib" ]]; then
  for so in "$FFMPEG_DIR"/lib/libavcodec.so* \
            "$FFMPEG_DIR"/lib/libavformat.so* \
            "$FFMPEG_DIR"/lib/libavutil.so* \
            "$FFMPEG_DIR"/lib/libswscale.so* \
            "$FFMPEG_DIR"/lib/libswresample.so*; do
    [[ -e "$so" ]] || continue
    cp -aL "$so" "$OUT/lib/" 2>/dev/null || true
  done
  [[ -f "$FFMPEG_DIR/LICENSE.txt" ]] && cp -a "$FFMPEG_DIR/LICENSE.txt" "$OUT/FFmpeg-LICENSE.txt"
fi

cat > "$OUT/run.sh" <<'EOF'
#!/usr/bin/env bash
DIR="$(cd "$(dirname "$0")" && pwd)"
export LD_LIBRARY_PATH="$DIR/lib:${LD_LIBRARY_PATH:-}"
exec "$DIR/m3u8-player" "$@"
EOF
chmod +x "$OUT/run.sh" "$OUT/$APP"

cat > "$OUT/README.txt" <<EOF
M3U8 Player (Linux x86_64)
=========================
运行：./run.sh
或：  LD_LIBRARY_PATH=./lib ./m3u8-player

若 lib/ 为空，表示已链接系统 FFmpeg，需本机安装对应运行时包，例如：
  Debian/Ubuntu: libavcodec / libavformat / libswscale / libswresample
  Fedora: ffmpeg-libs
  Arch: ffmpeg

许可：见 LICENSE.txt（及可选 FFmpeg-LICENSE.txt）。
EOF

echo "[3/4] 压缩 tar.gz"
mkdir -p "$DIST"
TAR="$DIST/$PKG.tar.gz"
rm -f "$TAR"
tar -C "$DIST" -czf "$TAR" "$PKG"

echo "[4/4] 完成"
ls -lh "$OUT"
echo
echo "目录: $OUT"
echo "压缩: $TAR"

#!/usr/bin/env bash
# 安装 Linux 构建依赖（Debian/Ubuntu 系示例），并提示 Fedora / Arch 等价包。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

detect_pm() {
  if command -v apt-get >/dev/null 2>&1; then echo apt
  elif command -v dnf >/dev/null 2>&1; then echo dnf
  elif command -v pacman >/dev/null 2>&1; then echo pacman
  else echo unknown
  fi
}

PM="$(detect_pm)"
echo "Package manager: $PM"

case "$PM" in
  apt)
    sudo apt-get update
    sudo apt-get install -y \
      build-essential pkg-config clang libclang-dev \
      libssl-dev \
      libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev \
      libasound2-dev libxkbcommon-dev libxkbcommon-x11-dev \
      libfontconfig1-dev libfreetype-dev \
      libwayland-dev libx11-dev libxcursor-dev \
      libxi-dev libxrandr-dev libxss-dev libgl1-mesa-dev
    ;;
  dnf)
    sudo dnf install -y \
      gcc make pkgconf-pkg-config clang clang-devel openssl-devel \
      ffmpeg-devel alsa-lib-devel libxkbcommon-devel libxkbcommon-x11-devel \
      fontconfig-devel freetype-devel wayland-devel \
      libX11-devel libXcursor-devel libXi-devel libXrandr-devel libXScrnSaver-devel \
      mesa-libGL-devel
    ;;
  pacman)
    sudo pacman -S --needed --noconfirm \
      base-devel pkgconf clang openssl \
      ffmpeg alsa-lib libxkbcommon libxkbcommon-x11 fontconfig freetype2 \
      wayland libx11 libxcursor libxi libxrandr libxss mesa
    ;;
  *)
    echo "未识别的包管理器。请手动安装：Rust stable、FFmpeg 开发库、ALSA、X11/Wayland、pkg-config、clang。" >&2
    exit 1
    ;;
esac

mkdir -p .cargo
if [[ ! -f .cargo/config.toml ]]; then
  cat > .cargo/config.toml <<'EOF'
# Linux：默认使用系统 FFmpeg（pkg-config）。
# 若使用自编译 FFmpeg，取消下一行并设置绝对路径：
# FFMPEG_DIR = { value = "/path/to/ffmpeg", relative = false }
EOF
  echo "Wrote .cargo/config.toml (system FFmpeg via pkg-config)"
fi

echo
echo "下一步："
echo "  rustup toolchain install stable"
echo "  rustup override set stable   # 若仓库 rust-toolchain 指向 Windows gnu"
echo "  cargo build --release"
echo "  ./scripts/package-linux.sh"

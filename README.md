# m3u8-player

桌面 HLS / M3U8 播放器（Rust + GPUI Kit + FFmpeg）。

支持点播与直播、前瞻预取、播放列表、下载缓存，以及全屏 / 快捷键控制。

设计说明见 [DESIGN.md](./DESIGN.md)。

## 功能

- 播放 `.m3u8`（点播 / 直播）
- 本地 HTTP 预取代理，弱网更顺滑
- 播放列表（txt）与侧栏管理
- 分片下载与历史记录
- 快捷键：`Space` 播放/暂停 · `←/→` ±5s · `↑/↓` 音量 · `F` 全屏 · `Esc` 退出全屏 · `Ctrl+O` 打开列表 · `Ctrl+F` 搜索

---

## 环境要求

### Windows（x64）

| 依赖 | 说明 |
|------|------|
| Rust | `stable`，主机建议 `x86_64-pc-windows-gnu`（链接 FFmpeg `.dll.a`） |
| WinLibs MinGW | `winget install BrechtSanders.WinLibs.POSIX.UCRT` |
| FFmpeg 9.1 LGPL shared | `scripts/setup-windows.ps1` 下载到 `vendor/ffmpeg/` |
| clang 头 | 脚本/文档中的 `vendor/clang23` + 仓库内 `vendor/clang-shim` |

### Linux（x86_64）

| 依赖 | 说明 |
|------|------|
| Rust | `stable`（主机默认即可；若仓库 `rust-toolchain.toml` 指向 Windows gnu，请 `rustup override set stable`） |
| 编译工具 | `build-essential` / `base-devel`、`pkg-config`、`clang`、`libclang` |
| FFmpeg 开发库 | `libavcodec` / `libavformat` / `libavutil` / `libswscale` / `libswresample` 的 `-dev` 包 |
| 音频 | ALSA 开发库（`libasound`，供 cpal） |
| 图形 / 窗口 | X11 与/或 Wayland、`libxkbcommon`、OpenGL/Mesa（GPUI） |

一键装依赖（Debian/Ubuntu / Fedora / Arch）：

```bash
chmod +x scripts/setup-linux.sh scripts/package-linux.sh
./scripts/setup-linux.sh
```

---

## 快速开始

### Windows

```powershell
winget install BrechtSanders.WinLibs.POSIX.UCRT
powershell -ExecutionPolicy Bypass -File .\scripts\setup-windows.ps1
cargo build --release
.\target\release\m3u8-player.exe
```

### Linux

```bash
./scripts/setup-linux.sh
rustup override set stable   # 如有需要
cargo build --release
./target/release/m3u8-player
```

无界面冒烟：

```bash
# Windows
.\target\release\m3u8-player.exe --smoke "https://example.com/index.m3u8" 15

# Linux
./target/release/m3u8-player --smoke "https://example.com/index.m3u8" 15
```

---

## 打包命令

### Windows portable（exe + FFmpeg DLL + zip）

在 Windows 本机：

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1
# 已构建过可跳过编译：
powershell -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1 -SkipBuild
```

在 Linux 上交叉编译 Win64（适合不想在 Windows 装工具链）：

```bash
# 依赖：mingw-w64、zip、rustup target x86_64-pc-windows-gnu
# GPUI D3D11：release 交叉编译需要预编译 .cso（仓库已带 vendor/gpui-d3d11-shaders；
# 升级 gpui 后可用 wine+mingw 重跑 ./scripts/prepare-gpui-shaders.sh）
chmod +x scripts/package-windows-cross.sh
./scripts/package-windows-cross.sh
# 已构建过：
SKIP_BUILD=1 ./scripts/package-windows-cross.sh
```

产物：

- `dist/m3u8-player-win64-portable/`
- `dist/m3u8-player-win64-portable.zip`

### Linux 目录 + tar.gz

```bash
./scripts/package-linux.sh
# 已构建过：
SKIP_BUILD=1 ./scripts/package-linux.sh
```

产物：

- `dist/m3u8-player-linux64/`（含 `run.sh`，必要时附带 `lib/*.so`）
- `dist/m3u8-player-linux64.tar.gz`

运行打包结果：

```bash
./dist/m3u8-player-linux64/run.sh
```

---

## 仓库结构

```
DESIGN.md      架构与交互设计
src/           应用、播放引擎、预取、下载、UI
scripts/       环境安装与打包
  setup-windows.ps1
  setup-linux.sh
  package-windows.ps1
  package-windows-cross.sh   # Linux → Win64 交叉打包
  prepare-gpui-shaders.sh    # 交叉编译用 D3D11 .cso
  package-linux.sh
vendor/        本地构建依赖（FFmpeg 等大文件默认不提交；gpui .cso 会提交）
dist/          打包输出（gitignore）
```

---

## 许可

- 本项目：`ISC`（见 `LICENSE`）
- 运行时链接 **FFmpeg LGPL**；分发二进制时请附带对应 FFmpeg 许可与源码获取方式。

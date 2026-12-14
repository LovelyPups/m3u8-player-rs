# Linux 交叉打包 Windows x64 · 设计

- 日期：2026-12-14
- 目标：在 Linux 上产出可在 Win11 x64（如 Core Ultra）直接运行的 portable 包

## 结论

- 目标三元组：`x86_64-pc-windows-gnu`（与现有 Windows WinLibs/gnu 方案一致）
- 链接器：系统 `x86_64-w64-mingw32-gcc`
- FFmpeg：BtbN win64 LGPL shared（与 `setup-windows.ps1` 同系列），放入 `vendor/ffmpeg/`
- 脚本：`scripts/package-windows-cross.sh` → `dist/m3u8-player-win64-portable/` + `.zip`
- 不改变 Linux 本机构建路径；交叉构建使用独立 target 目录产物

## 非目标

- 不做 win32 / ARM64
- 不在用户 Win11 上安装 MinGW / FFmpeg 开发环境

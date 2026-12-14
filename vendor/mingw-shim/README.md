# Mingw header shims for Linux → Windows bindgen

Ubuntu/Debian 自带的 mingw-w64 头可能缺较新的 Windows API 头。

当前包含：

- `d3d12video.h` — 来自 [mingw-w64](https://github.com/mingw-w64/mingw-w64) master（`ffmpeg-sys-next` 解析 `hwcontext_d3d12va.h` 需要）

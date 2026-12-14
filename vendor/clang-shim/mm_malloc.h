/* clang shim for bindgen.
 *
 * ffmpeg-sys 用 bindgen + libclang 解析 FFmpeg 头文件，clang 需要 MinGW 的系统头。
 * WinLibs (GCC 16) 的 lib/gcc/.../include 目录里带有 GCC 专用内联头
 * （mm_malloc.h → mmintrin.h），clang 23 无法解析（`__rdtsc` 已内置、__m64 语义变更）。
 *
 * FFmpeg 头文件并不使用 _mm_malloc 等 SIMD 分配内联，故这里用空壳声明代替，
 * 避免 clang 进入 GCC 的内联头目录。本目录必须在 -I 中排在 MinGW 头之前。
 */
#ifndef CLANG_SHIM_MM_MALLOC_H
#define CLANG_SHIM_MM_MALLOC_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

void *_mm_malloc(size_t size, size_t alignment);
void _mm_free(void *mem);
void *_mm_malloc_aligned(size_t size, size_t alignment, size_t preferred_alignment);
void _mm_free_aligned(void *mem);

#ifdef __cplusplus
}
#endif

#endif

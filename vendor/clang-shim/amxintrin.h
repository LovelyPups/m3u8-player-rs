/* clang shim for bindgen.
 *
 * clang 23 的 immintrin.h 会包含 AMX（Advanced Matrix Extensions）头文件，
 * 其中 __tile1024i / __tile256i 等类型带 aligned(64) + packed 表示，
 * bindgen 生成后 rustc 报 E0587（packed 与 align 冲突）。FFmpeg 头文件
 * 不使用 AMX，故用空壳屏蔽。本目录在 -I 中先于 clang 资源目录。
 */
#ifndef CLANG_SHIM_AMXINTRIN_H
#define CLANG_SHIM_AMXINTRIN_H
#endif

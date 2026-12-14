//! 构建脚本：把 FFmpeg 运行时 DLL 复制到可执行文件旁，开发期直接可运行。

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ffmpeg = env::var("FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            manifest.join("vendor/ffmpeg/ffmpeg-n9.1-34-g0cad0744d7-win64-lgpl-shared-9.1")
        });

    let bin = ffmpeg.join("bin");
    // 可执行文件目录：target/<profile>（CARGO_TARGET_DIR 或 manifest/target，PROFILE=debug|release）
    let target_dir = env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("target"));
    let profile_dir = target_dir.join(env::var("PROFILE").unwrap_or_else(|_| "debug".into()));

    let Ok(entries) = fs::read_dir(&bin) else {
        println!("cargo:warning=FFmpeg bin 目录不存在: {}", bin.display());
        return;
    };
    let mut copied = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dll")) {
            let Some(name) = path.file_name() else {
                continue;
            };
            if fs::copy(&path, profile_dir.join(name)).is_ok() {
                copied += 1;
            }
        }
    }
    println!("cargo:warning=已复制 {copied} 个 FFmpeg DLL 到 {}", profile_dir.display());
}

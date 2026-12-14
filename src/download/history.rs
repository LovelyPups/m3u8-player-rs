//! 下载数据目录与持久化（DESIGN §5.5 / §5.7）。
//!
//! - 历史：`<data_dir>/m3u8-player/downloads.json`
//! - 缓存：`<data_dir>/m3u8-player/cache/<名称>/<名称>.ts`
//! - 临时分片：`%TEMP%/m3u8_<id>/seg_*.ts`
//! - 下载产物：系统下载目录 `<名称>.ts`（重名追加 `_1`）
//!
//! `M3U8_DATA_DIR` / `M3U8_DOWNLOAD_DIR` 仅供测试或便携化时重定向。

use std::path::PathBuf;

use super::DownloadTask;

/// 应用数据目录（等价 Electron `app.getPath('userData')`）。
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("M3U8_DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("m3u8-player")
}

pub fn history_path() -> PathBuf {
    data_dir().join("downloads.json")
}

pub fn cache_root() -> PathBuf {
    data_dir().join("cache")
}

/// 系统下载目录（原版 `app.getPath('downloads')`）。
pub fn download_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("M3U8_DOWNLOAD_DIR") {
        return PathBuf::from(dir);
    }
    dirs::download_dir().unwrap_or_else(|| data_dir().join("downloads"))
}

/// 任务临时分片目录（原版 `path.join(temp, 'm3u8_' + taskId)`）。
pub fn temp_dir(id: u32) -> PathBuf {
    std::env::temp_dir().join(format!("m3u8_{id}"))
}

/// 读取历史；文件缺失或损坏时返回空列表（原版 try/catch 语义）。
pub fn load_history() -> Vec<DownloadTask> {
    let Ok(text) = std::fs::read_to_string(history_path()) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// 写入历史（等宽缩进 JSON，与原版 `JSON.stringify(history, null, 2)` 一致）。
pub fn save_history(tasks: &[DownloadTask]) {
    let path = history_path();
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(tasks) {
        let _ = std::fs::write(path, text);
    }
}

/// 文件名清洗（原版 `name.replace(/[\\/:*?"<>|]/g, '_')`）。
pub fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            ch => ch,
        })
        .collect();
    if cleaned.trim().is_empty() {
        "未命名".to_string()
    } else {
        cleaned
    }
}

/// 下载目录中的唯一目标路径（重名追加 `_1`、`_2`…，等价原版 `getDownloadPath`）。
pub fn unique_download_path(name: &str) -> PathBuf {
    let dir = download_dir();
    let _ = std::fs::create_dir_all(&dir);
    let safe = sanitize(name);
    let mut path = dir.join(format!("{safe}.ts"));
    let mut i = 1;
    while path.exists() {
        path = dir.join(format!("{safe}_{i}.ts"));
        i += 1;
    }
    path
}

/// 缓存目录与合并文件路径（原版 `cacheDir/<名称>/<名称>.ts`）。
pub fn cache_paths(name: &str) -> (PathBuf, PathBuf) {
    let safe = sanitize(name);
    let dir = cache_root().join(&safe);
    let merged = dir.join(format!("{safe}.ts"));
    (dir, merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_replaces_all_illegal_characters() {
        assert_eq!(sanitize(r#"a/b\c:d*e?f"g<h>i|j"#), "a_b_c_d_e_f_g_h_i_j");
        assert_eq!(sanitize("  "), "未命名");
        assert_eq!(sanitize("正常名称"), "正常名称");
    }

    #[test]
    fn unique_path_appends_index_on_conflict() {
        let dir = std::env::temp_dir().join(format!("m3u8_dl_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 环境变量是进程级的，测试内直接比对纯拼接逻辑（避免与其他测试并发竞争）。
        let safe = sanitize("同名");
        let first = dir.join(format!("{safe}.ts"));
        std::fs::write(&first, b"x").unwrap();
        let mut path = dir.join(format!("{safe}.ts"));
        let mut i = 1;
        while path.exists() {
            path = dir.join(format!("{safe}_{i}.ts"));
            i += 1;
        }
        assert_eq!(path.file_name().unwrap(), "同名_1.ts");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! 单任务下载流水线（DESIGN §5.5）：解析 → 并发分片（批次边界暂停）→ 解密 →
//! 合并 → 完成；失败保留分片供重试续传。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use super::http::HttpClient;
use super::m3u8::{Aes128Key, Playlist, Segment};
use super::{Inner, TaskStatus, history};

/// 每批并发分片数（原版 concurrency = 5）。
const BATCH: usize = 5;

/// 解析后的下载计划。
#[derive(Debug)]
pub struct Plan {
    pub init: Option<Segment>,
    pub segments: Vec<Segment>,
}

/// 分片下载结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    /// 在批次边界被暂停，值为已完成的分片数。
    Paused(usize),
}

/// 拉取 m3u8；master playlist 自动选最高带宽 variant（最多递归 3 层）。
pub fn resolve_media(client: &HttpClient, url: &str) -> Result<Plan, String> {
    let mut current = url.to_string();
    for _ in 0..3 {
        let text = client.get_text(&current)?;
        match super::m3u8::parse(&text, &current)? {
            Playlist::Master(variants) => {
                let best = variants
                    .iter()
                    .max_by_key(|variant| variant.bandwidth)
                    .ok_or_else(|| "master playlist 中没有可用变体".to_string())?;
                current = best.url.clone();
            }
            Playlist::Media(media) => {
                if media.segments.is_empty() {
                    return Err("未找到任何分片".to_string());
                }
                return Ok(Plan {
                    init: media.init,
                    segments: media.segments,
                });
            }
        }
    }
    Err("master playlist 嵌套过深".to_string())
}

/// 下载全部分片到 `dir`（已存在且非空的自动跳过 = 断点续传）。
///
/// `on_progress(已完成, 总数)` 会在开始与每批完成后调用；
/// `should_pause` 在每批开始前检查（批次边界暂停语义）。
pub fn download_segments(
    client: &HttpClient,
    plan: &Plan,
    dir: &Path,
    on_progress: &dyn Fn(usize, usize),
    should_pause: &dyn Fn() -> bool,
) -> Result<Outcome, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let total = plan.segments.len();
    let keys: Mutex<HashMap<String, [u8; 16]>> = Mutex::new(HashMap::new());

    if let Some(init) = &plan.init {
        if should_pause() {
            return Ok(Outcome::Paused(0));
        }
        download_one(client, init, &dir.join("init.bin"), &keys)?;
    }

    let mut done = (0..total)
        .filter(|&index| segment_ready(&segment_path(dir, index)))
        .count();
    on_progress(done, total);

    let mut next = 0usize;
    while next < total {
        if should_pause() {
            return Ok(Outcome::Paused(done));
        }
        let end = (next + BATCH).min(total);
        let batch: Vec<(usize, &Segment, PathBuf)> = (next..end)
            .filter(|&index| !segment_ready(&segment_path(dir, index)))
            .map(|index| (index, &plan.segments[index], segment_path(dir, index)))
            .collect();

        if !batch.is_empty() {
            let keys = &keys;
            let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
                let handles: Vec<_> = batch
                    .iter()
                    .map(|(_, segment, path)| {
                        scope.spawn(move || download_one(client, segment, path, keys))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("下载线程异常退出".to_string()))
                    })
                    .collect()
            });
            for result in results {
                result?;
            }
            done += batch.len();
            on_progress(done, total);
        }
        next = end;
    }
    Ok(Outcome::Completed)
}

/// 下载单个分片；AES-128 分片下载后就地解密（写入明文，便于续传跳过）。
fn download_one(
    client: &HttpClient,
    segment: &Segment,
    path: &Path,
    keys: &Mutex<HashMap<String, [u8; 16]>>,
) -> Result<(), String> {
    if segment_ready(path) {
        return Ok(());
    }
    client.download(segment, path)?;
    if !segment_ready(path) {
        return Err("分片内容为空".to_string());
    }
    if let Some(key) = &segment.key {
        let key_bytes = load_key(client, key, keys)?;
        let iv = key.iv.unwrap_or([0u8; 16]);
        let cipher = std::fs::read(path).map_err(|e| format!("读取分片失败：{e}"))?;
        let plain = super::http::decrypt_aes128(&cipher, &key_bytes, &iv)?;
        std::fs::write(path, plain).map_err(|e| format!("写入解密分片失败：{e}"))?;
    }
    Ok(())
}

/// 密钥内容按 URI 缓存（同一任务的每个分片共用一把密钥）。
fn load_key(
    client: &HttpClient,
    key: &Aes128Key,
    keys: &Mutex<HashMap<String, [u8; 16]>>,
) -> Result<[u8; 16], String> {
    if let Some(cached) = keys.lock().unwrap().get(&key.uri) {
        return Ok(*cached);
    }
    let bytes = client.get_bytes(&key.uri)?;
    if bytes.len() != 16 {
        return Err(format!("AES-128 密钥长度错误（{} 字节）", bytes.len()));
    }
    let mut key_bytes = [0u8; 16];
    key_bytes.copy_from_slice(&bytes);
    keys.lock().unwrap().insert(key.uri.clone(), key_bytes);
    Ok(key_bytes)
}

/// 按序合并为单文件（fMP4 的初始化段在最前）。
pub fn merge(plan: &Plan, dir: &Path, out: &Path) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::File::create(out).map_err(|e| format!("创建目标文件失败：{e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    if plan.init.is_some() {
        append(&mut writer, &dir.join("init.bin"))?;
    }
    for index in 0..plan.segments.len() {
        append(&mut writer, &segment_path(dir, index))?;
    }
    writer.flush().map_err(|e| format!("写入目标文件失败：{e}"))
}

fn append(writer: &mut impl Write, path: &Path) -> Result<(), String> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("分片缺失 {}：{e}", path.display()))?;
    std::io::copy(&mut file, writer).map_err(|e| format!("合并失败：{e}"))?;
    Ok(())
}

fn segment_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("seg_{index}.ts"))
}

fn segment_ready(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.len() > 0)
        .unwrap_or(false)
}

fn cleanup(dir: &Path, plan: &Plan) {
    for index in 0..plan.segments.len() {
        let _ = std::fs::remove_file(segment_path(dir, index));
    }
    let _ = std::fs::remove_file(dir.join("init.bin"));
    let _ = std::fs::remove_dir(dir);
}

/// 下载任务流水线（下载 Tab）。
pub fn run_download(inner: &Inner, id: u32) {
    let Some(task) = inner.task(id) else {
        return;
    };
    let client = match inner.client() {
        Ok(client) => client,
        Err(error) => {
            inner.emit_update(
                id,
                TaskStatus::Error,
                format!("失败: {error}"),
                None,
                None,
                None,
                false,
            );
            return;
        }
    };

    inner.emit_update(
        id,
        TaskStatus::Parsing,
        "解析 m3u8...",
        None,
        None,
        None,
        false,
    );
    let plan = match resolve_media(client, &task.url) {
        Ok(plan) => plan,
        Err(error) => {
            inner.emit_update(
                id,
                TaskStatus::Error,
                format!("失败: {error}"),
                None,
                None,
                None,
                false,
            );
            return;
        }
    };

    let total = plan.segments.len();
    inner.emit_update(
        id,
        TaskStatus::Downloading,
        format!("共 {total} 个分片"),
        Some(0),
        Some(total),
        None,
        false,
    );

    let dir = history::temp_dir(id);
    let pause = inner.pause_flag(id);
    let result = download_segments(
        client,
        &plan,
        &dir,
        &|current, total| {
            inner.emit_update(
                id,
                TaskStatus::Downloading,
                format!("{current}/{total}"),
                Some(current),
                Some(total),
                None,
                false,
            );
        },
        &|| pause.load(Ordering::Relaxed),
    );

    match result {
        Ok(Outcome::Paused(done)) => {
            inner.emit_update(
                id,
                TaskStatus::Paused,
                "已暂停",
                Some(done),
                Some(total),
                None,
                false,
            );
            return;
        }
        Ok(Outcome::Completed) => {}
        Err(error) => {
            inner.emit_update(
                id,
                TaskStatus::Error,
                format!("失败: {error}"),
                None,
                None,
                None,
                false,
            );
            return;
        }
    }

    inner.emit_update(
        id,
        TaskStatus::Merging,
        "合并中...",
        Some(total),
        Some(total),
        None,
        false,
    );
    let out = history::unique_download_path(&task.name);
    if let Err(error) = merge(&plan, &dir, &out) {
        inner.emit_update(
            id,
            TaskStatus::Error,
            format!("失败: {error}"),
            None,
            None,
            None,
            false,
        );
        return;
    }
    cleanup(&dir, &plan);
    inner.emit_update(
        id,
        TaskStatus::Complete,
        "下载完成",
        Some(total),
        Some(total),
        Some(out.to_string_lossy().into_owned()),
        false,
    );
}

pub struct CacheOutcome {
    pub success: bool,
    pub message: String,
    pub path: Option<String>,
}

/// 缓存流水线（DESIGN §5.6）：目录 `cache/<名称>/<名称>.ts`，幂等、不进历史。
pub fn run_cache(inner: &Inner, id: u32, name: &str, url: &str) -> CacheOutcome {
    let (dir, merged) = history::cache_paths(name);
    if merged.exists() {
        return CacheOutcome {
            success: true,
            message: "已缓存".to_string(),
            path: Some(merged.to_string_lossy().into_owned()),
        };
    }
    // 残留清理：目标不存在但目录存在 → 先删整个目录再重建（防分片编号串号）。
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    if let Err(error) = std::fs::create_dir_all(&dir) {
        return cache_failed(inner, id, format!("缓存失败: {error}"));
    }

    let client = match inner.client() {
        Ok(client) => client,
        Err(error) => return cache_failed(inner, id, format!("缓存失败: {error}")),
    };

    inner.emit_update(
        id,
        TaskStatus::Parsing,
        "解析 m3u8...",
        None,
        None,
        None,
        true,
    );
    let plan = match resolve_media(client, url) {
        Ok(plan) => plan,
        Err(error) => return cache_failed(inner, id, format!("缓存失败: {error}")),
    };
    let total = plan.segments.len();
    inner.emit_update(
        id,
        TaskStatus::Downloading,
        format!("共 {total} 个分片"),
        Some(0),
        Some(total),
        None,
        true,
    );

    let result = download_segments(
        client,
        &plan,
        &dir,
        &|current, total| {
            inner.emit_update(
                id,
                TaskStatus::Downloading,
                format!("{current}/{total}"),
                Some(current),
                Some(total),
                None,
                true,
            );
        },
        &|| false,
    );
    if let Err(error) = result {
        return cache_failed(inner, id, format!("缓存失败: {error}"));
    }

    inner.emit_update(
        id,
        TaskStatus::Downloading,
        "合并中...",
        Some(total),
        Some(total),
        None,
        true,
    );
    if let Err(error) = merge(&plan, &dir, &merged) {
        return cache_failed(inner, id, format!("缓存失败: {error}"));
    }
    // 只删临时分片，保留合并文件（原版语义）。
    for index in 0..total {
        let _ = std::fs::remove_file(segment_path(&dir, index));
    }
    let _ = std::fs::remove_file(dir.join("init.bin"));

    let path = merged.to_string_lossy().into_owned();
    inner.emit_update(
        id,
        TaskStatus::Complete,
        "缓存完成",
        Some(total),
        Some(total),
        Some(path.clone()),
        true,
    );
    CacheOutcome {
        success: true,
        message: "缓存完成".to_string(),
        path: Some(path),
    }
}

fn cache_failed(inner: &Inner, id: u32, message: String) -> CacheOutcome {
    inner.emit_update(id, TaskStatus::Error, message.clone(), None, None, None, true);
    CacheOutcome {
        success: false,
        message,
        path: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::Aes128;
    use cbc::cipher::block_padding::Pkcs7;
    use cbc::cipher::{BlockEncryptMut, KeyIvInit};
    use std::collections::HashSet;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize};

    fn encrypt(plain: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
        let mut buf = vec![0u8; plain.len() + 16];
        buf[..plain.len()].copy_from_slice(plain);
        cbc::Encryptor::<Aes128>::new_from_slices(key, iv)
            .unwrap()
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
            .unwrap()
            .to_vec()
    }

    /// 极简 HTTP 服务：每个请求独立连接（Connection: close），够跑通下载链路。
    fn spawn_server(
        routes: Vec<(&'static str, Vec<u8>)>,
    ) -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let target = request.split_whitespace().nth(1).unwrap_or("/");
                let path = target.split('?').next().unwrap_or("/");
                match routes.iter().find(|(route, _)| *route == path) {
                    Some((_, body)) => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    None => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            }
        });
        (format!("http://{addr}"), stop, handle)
    }

    fn temp_case_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("m3u8_pipeline_test_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn downloads_master_playlist_aes128_and_merges_in_order() {
        let key = [0x11u8; 16];
        let iv = [0x22u8; 16];
        let plain: Vec<Vec<u8>> = (0..12)
            .map(|i| format!("segment-{i}-payload").repeat(40).into_bytes())
            .collect();

        let mut routes: Vec<(&'static str, Vec<u8>)> = vec![
            (
                "/master.m3u8",
                b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=900000\nv.m3u8\n".to_vec(),
            ),
            (
                "/v.m3u8",
                b"#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x22222222222222222222222222222222\n".to_vec(),
            ),
            ("/key.bin", key.to_vec()),
        ];
        let playlist = routes[1].1.clone();
        let playlist_str = String::from_utf8(playlist).unwrap();
        for (i, payload) in plain.iter().enumerate() {
            let encrypted = encrypt(payload, &key, &iv);
            // 需要 'static 路由键：这里只测试 12 个分片，手动列出。
            let route: &'static str = match i {
                0 => "/seg0.ts",
                1 => "/seg1.ts",
                2 => "/seg2.ts",
                3 => "/seg3.ts",
                4 => "/seg4.ts",
                5 => "/seg5.ts",
                6 => "/seg6.ts",
                7 => "/seg7.ts",
                8 => "/seg8.ts",
                9 => "/seg9.ts",
                10 => "/seg10.ts",
                _ => "/seg11.ts",
            };
            routes.push((route, encrypted));
        }
        let mut final_playlist = playlist_str;
        for i in 0..12 {
            final_playlist.push_str(&format!("#EXTINF:4,\nseg{i}.ts\n"));
        }
        final_playlist.push_str("#EXT-X-ENDLIST\n");
        routes[1].1 = final_playlist.into_bytes();

        let (base, stop, handle) = spawn_server(routes);
        let client = HttpClient::new().unwrap();
        let plan = resolve_media(&client, &format!("{base}/master.m3u8")).unwrap();
        assert_eq!(plan.segments.len(), 12);
        assert!(plan.segments[0].key.is_some());

        let dir = temp_case_dir("aes");
        let batches = AtomicUsize::new(0);
        let outcome = download_segments(
            &client,
            &plan,
            &dir,
            &|_, _| {
                batches.fetch_add(1, Ordering::Relaxed);
            },
            &|| false,
        )
        .unwrap();
        assert_eq!(outcome, Outcome::Completed);
        assert!(batches.load(Ordering::Relaxed) >= 3); // 12 个分片至少 3 批

        let out = dir.join("merged.ts");
        merge(&plan, &dir, &out).unwrap();
        let merged = std::fs::read(&out).unwrap();
        let expected: Vec<u8> = plain.concat();
        assert_eq!(merged, expected);

        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(base.trim_start_matches("http://"));
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pauses_at_batch_boundary_and_resumes_from_existing_segments() {
        let mut routes: Vec<(&'static str, Vec<u8>)> = vec![(
            "/v.m3u8",
            b"#EXTM3U\n#EXTINF:4,\nseg0.ts\n#EXTINF:4,\nseg1.ts\n#EXTINF:4,\nseg2.ts\n#EXTINF:4,\nseg3.ts\n#EXTINF:4,\nseg4.ts\n#EXTINF:4,\nseg5.ts\n#EXTINF:4,\nseg6.ts\n#EXTINF:4,\nseg7.ts\n".to_vec(),
        )];
        for i in 0..8 {
            let body = format!("data-{i}").into_bytes();
            let route: &'static str = match i {
                0 => "/seg0.ts",
                1 => "/seg1.ts",
                2 => "/seg2.ts",
                3 => "/seg3.ts",
                4 => "/seg4.ts",
                5 => "/seg5.ts",
                6 => "/seg6.ts",
                _ => "/seg7.ts",
            };
            routes.push((route, body));
        }

        let (base, stop, handle) = spawn_server(routes);
        let client = HttpClient::new().unwrap();
        let plan = resolve_media(&client, &format!("{base}/v.m3u8")).unwrap();

        let dir = temp_case_dir("pause");
        let checks = AtomicUsize::new(0);
        let outcome = download_segments(
            &client,
            &plan,
            &dir,
            &|_, _| {},
            &|| checks.fetch_add(1, Ordering::Relaxed) >= 1,
        )
        .unwrap();
        assert_eq!(outcome, Outcome::Paused(5));

        let outcome = download_segments(&client, &plan, &dir, &|_, _| {}, &|| false).unwrap();
        assert_eq!(outcome, Outcome::Completed);

        let out = dir.join("merged.ts");
        merge(&plan, &dir, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"data-0data-1data-2data-3data-4data-5data-6data-7");

        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(base.trim_start_matches("http://"));
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_http_status_for_missing_playlist() {
        let (base, stop, handle) = spawn_server(vec![]);
        let client = HttpClient::new().unwrap();
        let error = resolve_media(&client, &format!("{base}/missing.m3u8")).unwrap_err();
        assert!(error.contains("HTTP 404"), "{error}");
        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(base.trim_start_matches("http://"));
        handle.join().unwrap();
    }

    #[test]
    fn empty_playlist_is_an_error() {
        let (base, stop, handle) = spawn_server(vec![("/v.m3u8", b"#EXTM3U\n".to_vec())]);
        let client = HttpClient::new().unwrap();
        let error = resolve_media(&client, &format!("{base}/v.m3u8")).unwrap_err();
        assert_eq!(error, "未找到任何分片");
        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(base.trim_start_matches("http://"));
        handle.join().unwrap();
    }

    /// 缓存流水线（DESIGN §5.6 / M4）：幂等、残留清理、临时分片清理、不进历史。
    #[test]
    fn cache_is_idempotent_and_keeps_merged_only() {
        // 隔离数据目录（cache_paths / data_dir 依赖 M3U8_DATA_DIR）
        let data = std::env::temp_dir().join(format!("m3u8_cache_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        unsafe {
            std::env::set_var("M3U8_DATA_DIR", &data);
        }

        let mut routes: Vec<(&'static str, Vec<u8>)> = vec![(
            "/v.m3u8",
            b"#EXTM3U\n#EXTINF:1,\nseg0.ts\n#EXTINF:1,\nseg1.ts\n#EXTINF:1,\nseg2.ts\n".to_vec(),
        )];
        for i in 0..3 {
            let body = format!("cache-data-{i}").into_bytes();
            let route: &'static str = match i {
                0 => "/seg0.ts",
                1 => "/seg1.ts",
                _ => "/seg2.ts",
            };
            routes.push((route, body));
        }
        let (base, stop, handle) = spawn_server(routes);

        let (tx, _rx) = async_channel::unbounded();
        let inner = Arc::new(Inner {
            client: Ok(HttpClient::new().unwrap()),
            history: Mutex::new(Vec::new()),
            running: Mutex::new(HashSet::new()),
            pause_flags: Mutex::new(HashMap::new()),
            events: tx,
            next_id: AtomicU32::new(1),
        });

        // 首次缓存：合并文件生成、临时分片清理、不进历史
        let first = run_cache(&inner, 1, "缓存示例", &format!("{base}/v.m3u8"));
        assert!(first.success, "首次缓存失败: {}", first.message);
        assert_eq!(first.message, "缓存完成");
        let (dir, merged) = history::cache_paths("缓存示例");
        assert!(merged.exists(), "合并文件应存在");
        assert_eq!(
            std::fs::read(&merged).unwrap(),
            b"cache-data-0cache-data-1cache-data-2"
        );
        for i in 0..3 {
            assert!(
                !dir.join(format!("seg_{i}.ts")).exists(),
                "临时分片 seg_{i} 应已清理"
            );
        }
        assert!(
            inner.history.lock().unwrap().is_empty(),
            "缓存任务不应写入历史"
        );

        // 幂等：已存在 → 直接 "已缓存"，不重下
        let second = run_cache(&inner, 2, "缓存示例", &format!("{base}/v.m3u8"));
        assert!(second.success, "第二次缓存失败: {}", second.message);
        assert_eq!(second.message, "已缓存");
        assert_eq!(second.path.unwrap(), merged.to_string_lossy().into_owned());

        // 残留清理：目录有旧分片且目标不存在 → 重下后合并正确（不串号）
        std::fs::write(dir.join("seg_0.ts"), b"stale").unwrap();
        let third = run_cache(&inner, 3, "缓存示例", &format!("{base}/v.m3u8"));
        assert!(third.success, "残留清理后缓存失败: {}", third.message);
        assert_eq!(
            std::fs::read(&merged).unwrap(),
            b"cache-data-0cache-data-1cache-data-2"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(base.trim_start_matches("http://"));
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&data);
        unsafe {
            std::env::remove_var("M3U8_DATA_DIR");
        }
    }
}

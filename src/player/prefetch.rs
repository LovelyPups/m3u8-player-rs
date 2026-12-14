//! HLS 分片前瞻缓存（约 60 秒）：本地 HTTP 代理 + 磁盘缓存 + 滑动窗口预取。
//!
//! FFmpeg 打开改写后的本地 playlist；分片请求经代理命中缓存或回源。
//! 解码队列深度不变，避免再现音画死锁。
//! 直播（无 ENDLIST）：周期性刷新 media playlist，点播入口则重写本地 index.m3u8。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::download::{parse_m3u8, ByteRange, HttpClient, MediaPlaylist, Playlist, Segment};

/// 点播前瞻窗口（秒）。
const LOOKAHEAD_SECS: f64 = 60.0;
/// 直播前瞻：贴着 live edge，避免囤太多旧分片拉高延迟。
const LIVE_LOOKAHEAD_SECS: f64 = 18.0;
/// 常规直播 playlist 刷新间隔。
const LIVE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// LL-HLS 刷新间隔（有 PART / PART-HOLD-BACK 时）。
const LL_LIVE_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
/// 预取并发。
const PREFETCH_CONCURRENCY: usize = 2;
/// 单源磁盘上限（字节）。
const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;

/// 已缓冲的时间区间（秒）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeRange {
    pub start: f64,
    pub end: f64,
}

/// ABR 可选变体（master 改写后经本地代理按需拉取）。
#[derive(Debug, Clone)]
pub struct AbrVariant {
    pub id: String,
    pub bandwidth: u64,
    pub width: u32,
    pub height: u32,
    /// 源站 media playlist URL。
    pub source_url: String,
    /// 本地代理 media playlist：`http://127.0.0.1:port/p/<id>.m3u8`。
    pub proxy_url: String,
}

#[derive(Clone)]
struct ResourceMeta {
    id: String,
    url: String,
    byte_range: Option<ByteRange>,
    /// 仅媒体分片有时间线；密钥/MAP 为 None。
    start: Option<f64>,
    duration: Option<f64>,
}

#[derive(Clone)]
struct CacheEntry {
    path: PathBuf,
    bytes: u64,
    stamp: u64,
}

struct Shared {
    stop: AtomicBool,
    yield_prefetch: AtomicBool,
    position: Mutex<f64>,
    /// id → 资源（分片 + 密钥 + MAP）。
    resources: Mutex<HashMap<String, ResourceMeta>>,
    /// 按时间排序的媒体分片 id。
    timeline: Mutex<Vec<String>>,
    ready: Mutex<HashSet<String>>,
    cache: Mutex<HashMap<String, CacheEntry>>,
    cache_bytes: AtomicU64,
    lru_tick: AtomicU64,
    buffered: Mutex<Vec<TimeRange>>,
    playlist_body: Mutex<Vec<u8>>,
    /// 嵌套 media playlist：id → 源站 URL（master 改写后由 `/p/<id>.m3u8` 拉取）。
    nested_playlists: Mutex<HashMap<String, String>>,
    root: PathBuf,
    client: HttpClient,
    port: AtomicU64,
    /// 无 ENDLIST 时为 true；出现 ENDLIST 后翻转为 false。
    is_live: AtomicBool,
    /// 用于刷新时间线的 media playlist 源站 URL。
    media_url: Mutex<String>,
    /// 入口为 media 时需周期性重写本地 index.m3u8（FFmpeg file 协议重读）。
    entry_is_media: AtomicBool,
    entry_playlist_path: PathBuf,
    last_live_refresh: Mutex<Instant>,
    /// 同一资源 id 只允许一个下载者；其余等待其完成，避免并发写同一个 `.part`。
    in_flight: Mutex<HashMap<String, Arc<(Mutex<bool>, Condvar)>>>,
    /// ABR 变体列表（按带宽升序）；空表示单码率 media。
    abr_variants: Mutex<Vec<AbrVariant>>,
    /// 当前 ABR 变体下标。
    abr_index: AtomicU64,
    /// LL-HLS：更快刷新 playlist。
    low_latency: AtomicBool,
}

/// 一次播放源的预取会话；Drop 时停止代理与预取线程。
pub struct PrefetchSession {
    shared: Arc<Shared>,
    local_url: String,
    port: u16,
    last_underruns: AtomicU64,
    last_abr_switch: Mutex<Instant>,
    _proxy: thread::JoinHandle<()>,
    _worker: thread::JoinHandle<()>,
}

impl PrefetchSession {
    /// 解析源 playlist、启动本地代理与预取；失败则返回 Err（调用方回退直连）。
    pub fn start(source_url: &str) -> Result<Self, String> {
        let client = HttpClient::new()?;
        let root = cache_root(source_url)?;
        fs::create_dir_all(&root).map_err(|e| format!("创建预取目录失败：{e}"))?;

        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("绑定预取端口失败：{e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("读取预取地址失败：{e}"))?;
        let port = addr.port();

        let source_text = client.get_text(source_url)?;
        let prepared = prepare_entry_playlist(&client, source_url, &source_text, port)?;

        // 本地 .m3u8 文件给 FFmpeg 打开（比自建 HTTP 提供 playlist 更稳）。
        // 路径用正斜杠，避免 Windows 反斜杠在部分 FFmpeg 构建上解析异常。
        let playlist_path = root.join("index.m3u8");
        fs::write(&playlist_path, prepared.playlist_body.as_bytes())
            .map_err(|e| format!("写入预取 playlist 失败：{e}"))?;
        // ABR：优先打开当前变体的代理 media URL，避免 FFmpeg 探 master 拉多路。
        let local_url = prepared
            .demux_url
            .unwrap_or_else(|| playlist_path.to_string_lossy().replace('\\', "/"));

        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            yield_prefetch: AtomicBool::new(false),
            position: Mutex::new(0.0),
            resources: Mutex::new(prepared.resources),
            timeline: Mutex::new(prepared.timeline),
            ready: Mutex::new(HashSet::new()),
            cache: Mutex::new(HashMap::new()),
            cache_bytes: AtomicU64::new(0),
            lru_tick: AtomicU64::new(1),
            buffered: Mutex::new(Vec::new()),
            playlist_body: Mutex::new(prepared.playlist_body.into_bytes()),
            nested_playlists: Mutex::new(prepared.nested),
            root,
            client,
            port: AtomicU64::new(port as u64),
            is_live: AtomicBool::new(prepared.is_live),
            media_url: Mutex::new(prepared.media_url),
            entry_is_media: AtomicBool::new(prepared.entry_is_media),
            entry_playlist_path: playlist_path,
            last_live_refresh: Mutex::new(Instant::now()),
            in_flight: Mutex::new(HashMap::new()),
            abr_variants: Mutex::new(prepared.variants),
            abr_index: AtomicU64::new(prepared.abr_index as u64),
            low_latency: AtomicBool::new(prepared.low_latency),
        });

        hydrate_existing(&shared);

        let s = shared.clone();
        let proxy = thread::Builder::new()
            .name("prefetch-proxy".into())
            .spawn(move || proxy_loop(listener, s))
            .map_err(|e| format!("启动预取代理失败：{e}"))?;

        // 仅同步预热 MAP/密钥（小文件）；媒体分片放到后台，避免大 TS 堵死 open。
        warm_keys_and_maps(&shared);

        let s = shared.clone();
        let worker = thread::Builder::new()
            .name("prefetch-worker".into())
            .spawn(move || worker_loop(s))
            .map_err(|e| format!("启动预取线程失败：{e}"))?;

        // 分片预热异步进行：本源约 20s/片时，同步预热 3 片会卡 UI 数十秒。
        let s = shared.clone();
        thread::Builder::new()
            .name("prefetch-warm".into())
            .spawn(move || warm_segments(&s, 3))
            .ok();

        Ok(Self {
            shared,
            local_url,
            port,
            last_underruns: AtomicU64::new(0),
            last_abr_switch: Mutex::new(Instant::now()),
            _proxy: proxy,
            _worker: worker,
        })
    }

    pub fn local_url(&self) -> &str {
        &self.local_url
    }

    pub fn set_position(&self, secs: f64) {
        *self.shared.position.lock().unwrap() = secs.max(0.0);
    }

    pub fn abr_variants(&self) -> Vec<AbrVariant> {
        self.shared.abr_variants.lock().unwrap().clone()
    }

    pub fn abr_index(&self) -> usize {
        self.shared.abr_index.load(Ordering::Relaxed) as usize
    }

    /// 根据环形缓冲水位与欠载次数决定是否切变体。
    /// 返回 `Some(proxy_url)` 时 demux 应重开该 URL 并从当前 PTS 起播。
    pub fn on_playback_stats(
        &self,
        pos: f64,
        underruns: u64,
        ring_secs: f64,
    ) -> Option<String> {
        self.set_position(pos);
        let prev = self.last_underruns.swap(underruns, Ordering::Relaxed);
        let underrun_rising = underruns > prev;
        self.shared
            .yield_prefetch
            .store(underrun_rising, Ordering::Relaxed);

        let variants = self.shared.abr_variants.lock().unwrap();
        if variants.len() < 2 {
            return None;
        }
        {
            let last = *self.last_abr_switch.lock().unwrap();
            if last.elapsed() < Duration::from_secs(8) {
                return None;
            }
        }
        let idx = self.shared.abr_index.load(Ordering::Relaxed) as usize;
        let idx = idx.min(variants.len() - 1);
        let mut next = idx;
        if underrun_rising || ring_secs < 0.35 {
            if idx > 0 {
                next = idx - 1;
            }
        } else if ring_secs > 2.5 && !underrun_rising && idx + 1 < variants.len() {
            next = idx + 1;
        }
        if next == idx {
            return None;
        }
        let url = variants[next].proxy_url.clone();
        let source = variants[next].source_url.clone();
        drop(variants);
        self.shared.abr_index.store(next as u64, Ordering::Relaxed);
        *self.shared.media_url.lock().unwrap() = source;
        maybe_refresh_live(&self.shared);
        *self.last_abr_switch.lock().unwrap() = Instant::now();
        Some(url)
    }

    pub fn buffered_ranges(&self) -> Vec<TimeRange> {
        self.shared.buffered.lock().unwrap().clone()
    }

    pub fn is_live(&self) -> bool {
        self.shared.is_live.load(Ordering::Relaxed)
    }

    /// 当前时间线末端（秒）；无分片时返回 None。
    pub fn live_edge(&self) -> Option<f64> {
        let timeline = self.shared.timeline.lock().unwrap();
        let resources = self.shared.resources.lock().unwrap();
        let id = timeline.last()?;
        let meta = resources.get(id)?;
        Some(meta.start? + meta.duration?)
    }
}

impl Drop for PrefetchSession {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], self.port)),
            Duration::from_millis(80),
        );
    }
}

fn cache_root(source_url: &str) -> Result<PathBuf, String> {
    let base = dirs::data_dir().ok_or_else(|| "无法解析应用数据目录".to_string())?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source_url.hash(&mut hasher);
    Ok(base
        .join("m3u8-player")
        .join("prefetch")
        .join(format!("{:016x}", hasher.finish())))
}

struct PreparedEntry {
    playlist_body: String,
    resources: HashMap<String, ResourceMeta>,
    timeline: Vec<String>,
    nested: HashMap<String, String>,
    is_live: bool,
    media_url: String,
    entry_is_media: bool,
    variants: Vec<AbrVariant>,
    abr_index: usize,
    low_latency: bool,
    /// demux 打开地址：有 ABR 时用当前变体代理 URL。
    demux_url: Option<String>,
}

/// 入口 playlist：media 直接改写；master 改写变体 URI 为 `/p/<id>.m3u8`，
/// 并预解析最高带宽 media 供预取时间线。demux 直接打开选中变体，便于 ABR 切换。
fn prepare_entry_playlist(
    client: &HttpClient,
    source_url: &str,
    source_text: &str,
    port: u16,
) -> Result<PreparedEntry, String> {
    match parse_m3u8(source_text, source_url)? {
        Playlist::Media(media) => {
            if media.segments.is_empty() {
                return Err("media playlist 无分片".into());
            }
            let is_live = !media.end_list;
            let low_latency = media.low_latency;
            let (resources, timeline) = build_resources(&media);
            let body = rewrite_playlist_text(source_text, source_url, port);
            Ok(PreparedEntry {
                playlist_body: body,
                resources,
                timeline,
                nested: HashMap::new(),
                is_live,
                media_url: source_url.to_string(),
                entry_is_media: true,
                variants: Vec::new(),
                abr_index: 0,
                low_latency,
                demux_url: None,
            })
        }
        Playlist::Master(raw_variants) => {
            if raw_variants.is_empty() {
                return Err("master playlist 无变体".into());
            }
            let mut nested = HashMap::new();
            let body = rewrite_master_text(source_text, source_url, port, &mut nested);
            // 按带宽升序，便于 ABR 下标 ±1 阶梯切换。
            let mut sorted = raw_variants;
            sorted.sort_by_key(|v| v.bandwidth);
            let mut abr = Vec::with_capacity(sorted.len());
            for v in &sorted {
                let id = resource_id(&v.url, None);
                nested.insert(id.clone(), v.url.clone());
                abr.push(AbrVariant {
                    id: id.clone(),
                    bandwidth: v.bandwidth,
                    width: v.width,
                    height: v.height,
                    source_url: v.url.clone(),
                    proxy_url: format!("http://127.0.0.1:{port}/p/{id}.m3u8"),
                });
            }
            let abr_index = abr.len() - 1; // 开播选最高
            let best = &abr[abr_index];
            let media_text = client.get_text(&best.source_url)?;
            let media = match parse_m3u8(&media_text, &best.source_url)? {
                Playlist::Media(m) if !m.segments.is_empty() => m,
                _ => return Err("最高带宽变体不是有效 media playlist".into()),
            };
            let is_live = !media.end_list;
            let low_latency = media.low_latency;
            let (resources, timeline) = build_resources(&media);
            let demux_url = Some(best.proxy_url.clone());
            Ok(PreparedEntry {
                playlist_body: body,
                resources,
                timeline,
                nested,
                is_live,
                media_url: best.source_url.clone(),
                entry_is_media: false,
                variants: abr,
                abr_index,
                low_latency,
                demux_url,
            })
        }
    }
}

/// 改写 master：STREAM-INF 下一行 URI、以及 EXT-X-MEDIA 的 URI= 指向本地 `/p/`。
fn rewrite_master_text(
    raw: &str,
    base_url: &str,
    port: u16,
    nested: &mut HashMap<String, String>,
) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    let mut pending_variant = false;
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            out.push('\n');
            continue;
        }
        if line.starts_with("#EXT-X-STREAM-INF:") {
            pending_variant = true;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            out.push_str(&rewrite_media_tag_line(rest, base_url, port, nested));
            out.push('\n');
            continue;
        }
        if pending_variant && !line.starts_with('#') {
            let abs = resolve_uri(base_url, line);
            let id = resource_id(&abs, None);
            nested.insert(id.clone(), abs);
            out.push_str(&format!("http://127.0.0.1:{port}/p/{id}.m3u8\n"));
            pending_variant = false;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn rewrite_media_tag_line(
    attrs: &str,
    base_url: &str,
    port: u16,
    nested: &mut HashMap<String, String>,
) -> String {
    // 仅当存在 URI= 时改写（音轨/字幕外挂 playlist）
    if !attrs.to_ascii_uppercase().contains("URI=") {
        return format!("#EXT-X-MEDIA:{attrs}");
    }
    let mut uri_val: Option<String> = None;
    let mut kept = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;
    let mut items = Vec::new();
    for ch in attrs.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                buf.push(ch);
            }
            ',' if !in_quotes => items.push(std::mem::take(&mut buf)),
            _ => buf.push(ch),
        }
    }
    items.push(buf);
    for item in items {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if let Some((k, v)) = item.split_once('=') {
            if k.trim().eq_ignore_ascii_case("URI") {
                uri_val = Some(v.trim().trim_matches('"').to_string());
                continue;
            }
        }
        kept.push(item.to_string());
    }
    let Some(uri) = uri_val else {
        return format!("#EXT-X-MEDIA:{attrs}");
    };
    let abs = resolve_uri(base_url, &uri);
    let id = resource_id(&abs, None);
    nested.insert(id.clone(), abs);
    kept.insert(0, format!("URI=\"http://127.0.0.1:{port}/p/{id}.m3u8\""));
    format!("#EXT-X-MEDIA:{}", kept.join(","))
}

fn resource_id(url: &str, byte_range: Option<ByteRange>) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    byte_range.map(|r| (r.offset, r.length)).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn build_resources(media: &MediaPlaylist) -> (HashMap<String, ResourceMeta>, Vec<String>) {
    let mut resources = HashMap::new();
    let mut timeline = Vec::new();
    let mut t = 0.0f64;

    if let Some(init) = &media.init {
        let id = resource_id(&init.url, init.byte_range);
        resources.insert(
            id.clone(),
            ResourceMeta {
                id,
                url: init.url.clone(),
                byte_range: init.byte_range,
                start: None,
                duration: None,
            },
        );
    }

    for seg in &media.segments {
        if let Some(key) = &seg.key {
            let kid = resource_id(&key.uri, None);
            resources.entry(kid.clone()).or_insert(ResourceMeta {
                id: kid,
                url: key.uri.clone(),
                byte_range: None,
                start: None,
                duration: None,
            });
        }

        let duration = seg.duration_ms as f64 / 1000.0;
        let id = resource_id(&seg.url, seg.byte_range);
        resources.insert(
            id.clone(),
            ResourceMeta {
                id: id.clone(),
                url: seg.url.clone(),
                byte_range: seg.byte_range,
                start: Some(t),
                duration: Some(duration),
            },
        );
        timeline.push(id);
        t += duration;
    }

    (resources, timeline)
}

/// 保留原始标签，只把分片/密钥/MAP 的 URI 改写到本地代理。
/// `EXT-X-BYTERANGE` 并入资源 id 后不再输出，避免对已切片内容二次 Range。
/// FFmpeg HLS 默认要求分片 URL 带常见扩展名；代理路径用「id + 原扩展名」。
fn proxy_url(port: u16, id: &str, original_url: &str) -> String {
    let ext = url_media_ext(original_url);
    format!("http://127.0.0.1:{port}/c/{id}.{ext}")
}

fn url_media_ext(url: &str) -> &'static str {
    let path = url.split('?').next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    const EXTS: &[&str] = &[
        "m4s", "mp4", "m4a", "m4v", "ts", "aac", "vtt", "webvtt", "cmfv", "cmfa", "fmp4",
    ];
    for &ext in EXTS {
        if lower.ends_with(ext) && lower.as_bytes().get(lower.len() - ext.len() - 1) == Some(&b'.')
        {
            return ext;
        }
    }
    // 无后缀：密钥用 mp4 扩展名仅满足白名单（内容仍是密钥字节）；分片兜底 ts。
    if lower.contains("key") {
        "mp4"
    } else {
        "ts"
    }
}

/// 从 `/c/<id>.<ext>` 取出缓存 id。
fn cache_id_from_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/c/")?;
    let rest = rest.split('?').next().unwrap_or(rest);
    if rest.is_empty() || rest.contains("..") || rest.contains('/') || rest.contains('\\') {
        return None;
    }
    // id 为 16 位 hex，其后可选 .ext
    Some(rest.split('.').next().unwrap_or(rest))
}

fn rewrite_playlist_text(raw: &str, base_url: &str, port: u16) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    // (length, explicit_offset?)
    let mut pending_range: Option<(u64, Option<u64>)> = None;
    let mut last_range_url: Option<String> = None;
    let mut last_range_end: u64 = 0;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            out.push('\n');
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_range = parse_byterange_pending(rest.trim());
            // 不输出：range 打进下一行 URI 的缓存 id
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            out.push_str(&rewrite_uri_attr_line(
                "#EXT-X-KEY:",
                rest,
                base_url,
                port,
                None,
            ));
            out.push('\n');
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let br = extract_map_byterange(rest);
            out.push_str(&rewrite_uri_attr_line(
                "#EXT-X-MAP:",
                rest,
                base_url,
                port,
                br,
            ));
            out.push('\n');
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-PART:") {
            out.push_str(&rewrite_uri_attr_line(
                "#EXT-X-PART:",
                rest,
                base_url,
                port,
                None,
            ));
            out.push('\n');
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-PRELOAD-HINT:") {
            out.push_str(&rewrite_uri_attr_line(
                "#EXT-X-PRELOAD-HINT:",
                rest,
                base_url,
                port,
                None,
            ));
            out.push('\n');
            continue;
        }

        if line.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        // URI 行
        let abs = resolve_uri(base_url, line);
        let range = pending_range.take().map(|(length, offset)| {
            let offset = match offset {
                Some(o) => o,
                None => {
                    if last_range_url.as_deref() == Some(abs.as_str()) {
                        last_range_end
                    } else {
                        0
                    }
                }
            };
            let br = ByteRange { offset, length };
            last_range_url = Some(abs.clone());
            last_range_end = br.offset + br.length;
            br
        });
        let id = resource_id(&abs, range);
        out.push_str(&proxy_url(port, &id, &abs));
        out.push('\n');
    }
    out
}

fn parse_byterange_pending(rest: &str) -> Option<(u64, Option<u64>)> {
    let mut it = rest.splitn(2, '@');
    let length = it.next()?.trim().parse().ok()?;
    let offset = it.next().and_then(|v| v.trim().parse().ok());
    Some((length, offset))
}

fn parse_byterange_attr(rest: &str) -> Option<ByteRange> {
    let (length, offset) = parse_byterange_pending(rest)?;
    Some(ByteRange {
        offset: offset.unwrap_or(0),
        length,
    })
}

fn extract_map_byterange(attrs: &str) -> Option<ByteRange> {
    // BYTERANGE="100@0" 或 BYTERANGE=100@0
    for part in attrs.split(',') {
        let part = part.trim();
        if let Some(v) = part
            .strip_prefix("BYTERANGE=")
            .or_else(|| part.strip_prefix("BYTERANGE ="))
        {
            return parse_byterange_attr(v.trim().trim_matches('"'));
        }
    }
    None
}

fn rewrite_uri_attr_line(
    prefix: &str,
    attrs: &str,
    base_url: &str,
    port: u16,
    force_range: Option<ByteRange>,
) -> String {
    // 抽出 URI="..."，其余属性原样保留（去掉 BYTERANGE，因已打进 id）
    let mut uri_val: Option<String> = None;
    let mut kept = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;
    let mut items = Vec::new();
    for ch in attrs.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                buf.push(ch);
            }
            ',' if !in_quotes => {
                items.push(std::mem::take(&mut buf));
            }
            _ => buf.push(ch),
        }
    }
    items.push(buf);

    for item in items {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if let Some((k, v)) = item.split_once('=') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("URI") {
                uri_val = Some(v.trim().trim_matches('"').to_string());
                continue;
            }
            if key.eq_ignore_ascii_case("BYTERANGE") {
                continue;
            }
        }
        kept.push(item.to_string());
    }

    let Some(uri) = uri_val else {
        return format!("{prefix}{attrs}");
    };
    let abs = resolve_uri(base_url, &uri);
    let id = resource_id(&abs, force_range.or_else(|| extract_map_byterange(attrs)));
    let proxied = proxy_url(port, &id, &abs);
    kept.insert(0, format!("URI=\"{proxied}\""));
    format!("{prefix}{}", kept.join(","))
}

fn resolve_uri(base: &str, uri: &str) -> String {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }
    if let Ok(base) = url::Url::parse(base) {
        if let Ok(joined) = base.join(uri) {
            return joined.to_string();
        }
    }
    match base.rfind('/') {
        Some(ix) => format!("{}{}", &base[..=ix], uri),
        None => uri.to_string(),
    }
}

/// 解析 HTTP 请求目标路径（兼容 origin-form 与 absolute-form）。
fn http_request_path(target: &str) -> &str {
    let target = target.split('?').next().unwrap_or(target);
    if let Some(rest) = target.strip_prefix("http://") {
        return rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    }
    if let Some(rest) = target.strip_prefix("https://") {
        return rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    }
    if target.is_empty() {
        "/"
    } else {
        target
    }
}

fn hydrate_existing(shared: &Shared) {
    let Ok(entries) = fs::read_dir(&shared.root) else {
        return;
    };
    let mut cache = shared.cache.lock().unwrap();
    let mut ready = shared.ready.lock().unwrap();
    let mut total = 0u64;
    for ent in entries.flatten() {
        let path = ent.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
        else {
            continue;
        };
        if name.ends_with(".part") {
            continue;
        }
        let Ok(meta) = ent.metadata() else {
            continue;
        };
        let bytes = meta.len();
        total += bytes;
        let stamp = shared.lru_tick.fetch_add(1, Ordering::Relaxed);
        cache.insert(
            name.clone(),
            CacheEntry {
                path,
                bytes,
                stamp,
            },
        );
        ready.insert(name);
    }
    shared.cache_bytes.store(total, Ordering::Relaxed);
    drop(cache);
    drop(ready);
    recompute_buffered(shared);
}

fn recompute_buffered(shared: &Shared) {
    let timeline = shared.timeline.lock().unwrap().clone();
    let resources = shared.resources.lock().unwrap();
    let ready = shared.ready.lock().unwrap();
    let mut ranges: Vec<TimeRange> = Vec::new();
    for id in timeline {
        let Some(meta) = resources.get(&id) else {
            continue;
        };
        let (Some(start), Some(duration)) = (meta.start, meta.duration) else {
            continue;
        };
        if !ready.contains(&id) || duration <= 0.0 {
            continue;
        }
        let end = start + duration;
        if let Some(last) = ranges.last_mut() {
            if start <= last.end + 0.05 {
                last.end = last.end.max(end);
                continue;
            }
        }
        ranges.push(TimeRange { start, end });
    }
    *shared.buffered.lock().unwrap() = ranges;
}

fn proxy_loop(listener: TcpListener, shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Relaxed) {
        let Ok((stream, _)) = listener.accept() else {
            continue;
        };
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let s = shared.clone();
        thread::spawn(move || {
            let _ = handle_client(stream, &s);
        });
    }
}

fn handle_client(mut stream: TcpStream, shared: &Shared) -> Result<(), ()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));

    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf).map_err(|_| ())?;
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let line = req.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = http_request_path(parts.next().unwrap_or("/"));
    if method != "GET" && method != "HEAD" {
        let _ = write_response(&mut stream, 405, "text/plain", b"method not allowed");
        return Ok(());
    }

    if path.starts_with("/playlist.m3u8") {
        let body = shared.playlist_body.lock().unwrap().clone();
        let _ = write_response(&mut stream, 200, "application/vnd.apple.mpegurl", &body);
        return Ok(());
    }

    if path.starts_with("/p/") {
        match serve_nested_playlist(shared, path) {
            Ok(body) => {
                let _ = write_response(
                    &mut stream,
                    200,
                    "application/vnd.apple.mpegurl",
                    &body,
                );
            }
            Err(err) => {
                let _ = write_response(&mut stream, 502, "text/plain", err.as_bytes());
            }
        }
        return Ok(());
    }

    if path.starts_with("/c/") {
        let Some(id) = cache_id_from_path(path) else {
            let _ = write_response(&mut stream, 400, "text/plain", b"bad id");
            return Ok(());
        };
        match ensure_cached(shared, id) {
            Ok(data) => {
                touch_lru(shared, id);
                if method == "HEAD" {
                    let _ = write_headers_only(
                        &mut stream,
                        200,
                        "application/octet-stream",
                        data.len(),
                    );
                } else {
                    let _ = write_response(&mut stream, 200, "application/octet-stream", &data);
                }
            }
            Err(err) => {
                let msg = err.into_bytes();
                let _ = write_response(&mut stream, 502, "text/plain", &msg);
            }
        }
        return Ok(());
    }

    let _ = write_response(&mut stream, 404, "text/plain", b"not found");
    Ok(())
}

fn write_headers_only(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    len: usize,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes())
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write_headers_only(stream, status, content_type, body.len())?;
    stream.write_all(body)
}

fn touch_lru(shared: &Shared, id: &str) {
    let stamp = shared.lru_tick.fetch_add(1, Ordering::Relaxed);
    if let Some(ent) = shared.cache.lock().unwrap().get_mut(id) {
        ent.stamp = stamp;
    }
}

fn serve_nested_playlist(shared: &Shared, path: &str) -> Result<Vec<u8>, String> {
    let id = path
        .strip_prefix("/p/")
        .and_then(|rest| {
            let rest = rest.split('?').next().unwrap_or(rest);
            rest.split('.').next()
        })
        .filter(|id| !id.is_empty() && !id.contains("..") && !id.contains('/') && !id.contains('\\'))
        .ok_or_else(|| "bad playlist id".to_string())?;

    let url = shared
        .nested_playlists
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or_else(|| format!("未知 playlist id：{id}"))?;

    let text = shared.client.get_text(&url)?;
    if let Ok(Playlist::Media(media)) = parse_m3u8(&text, &url) {
        let (res, _tl) = build_resources(&media);
        let mut resources = shared.resources.lock().unwrap();
        for (k, v) in res {
            resources.entry(k).or_insert(v);
        }
    }
    let port = shared.port.load(Ordering::Relaxed) as u16;
    let rewritten = rewrite_playlist_text(&text, &url, port);
    Ok(rewritten.into_bytes())
}

fn ensure_cached(shared: &Shared, id: &str) -> Result<Vec<u8>, String> {
    if let Some(ent) = shared.cache.lock().unwrap().get(id).cloned() {
        return fs::read(&ent.path).map_err(|e| format!("读缓存失败：{e}"));
    }
    let meta = shared
        .resources
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or_else(|| format!("未知资源 id：{id}"))?;
    fetch_and_store(shared, &meta)
}

fn fetch_and_store(shared: &Shared, meta: &ResourceMeta) -> Result<Vec<u8>, String> {
    let path = shared.root.join(&meta.id);
    if path.is_file() {
        let data = fs::read(&path).map_err(|e| format!("读缓存失败：{e}"))?;
        insert_cache(shared, &meta.id, path, data.len() as u64);
        shared.ready.lock().unwrap().insert(meta.id.clone());
        recompute_buffered(shared);
        return Ok(data);
    }

    // in-flight 去重：同 id 只允许一个下载者写 `{id}.part`。
    let gate = {
        let mut map = shared.in_flight.lock().unwrap();
        if let Some(existing) = map.get(&meta.id).cloned() {
            drop(map);
            let (done, cv) = &*existing;
            let mut finished = done.lock().unwrap();
            while !*finished {
                finished = cv.wait(finished).unwrap();
            }
            drop(finished);
            // 下载者已结束：命中则读缓存，失败则向上返回（避免再开并发写）。
            if path.is_file() {
                let data = fs::read(&path).map_err(|e| format!("读缓存失败：{e}"))?;
                insert_cache(shared, &meta.id, path, data.len() as u64);
                shared.ready.lock().unwrap().insert(meta.id.clone());
                recompute_buffered(shared);
                return Ok(data);
            }
            if let Some(ent) = shared.cache.lock().unwrap().get(&meta.id).cloned() {
                return fs::read(&ent.path).map_err(|e| format!("读缓存失败：{e}"));
            }
            return Err(format!("资源 {} 并发下载失败", meta.id));
        }
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        map.insert(meta.id.clone(), gate.clone());
        gate
    };

    let result = (|| {
        let tmp = shared.root.join(format!("{}.part", meta.id));
        let segment = Segment {
            url: meta.url.clone(),
            byte_range: meta.byte_range,
            key: None,
            duration_ms: meta
                .duration
                .map(|d| (d * 1000.0).round() as u64)
                .unwrap_or(0),
        };
        shared.client.download(&segment, &tmp)?;
        let data = fs::read(&tmp).map_err(|e| format!("读临时文件失败：{e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("提交缓存失败：{e}"))?;
        insert_cache(shared, &meta.id, path, data.len() as u64);
        shared.ready.lock().unwrap().insert(meta.id.clone());
        recompute_buffered(shared);
        evict_if_needed(shared);
        Ok(data)
    })();

    {
        let (done, cv) = &*gate;
        *done.lock().unwrap() = true;
        cv.notify_all();
    }
    shared.in_flight.lock().unwrap().remove(&meta.id);
    result
}

fn insert_cache(shared: &Shared, id: &str, path: PathBuf, bytes: u64) {
    let stamp = shared.lru_tick.fetch_add(1, Ordering::Relaxed);
    let mut cache = shared.cache.lock().unwrap();
    if let Some(old) = cache.insert(
        id.to_string(),
        CacheEntry {
            path,
            bytes,
            stamp,
        },
    ) {
        shared
            .cache_bytes
            .fetch_sub(old.bytes, Ordering::Relaxed);
    }
    shared.cache_bytes.fetch_add(bytes, Ordering::Relaxed);
}

fn evict_if_needed(shared: &Shared) {
    while shared.cache_bytes.load(Ordering::Relaxed) > MAX_CACHE_BYTES {
        let victim = {
            let cache = shared.cache.lock().unwrap();
            cache
                .iter()
                .min_by_key(|(_, e)| e.stamp)
                .map(|(id, e)| (id.clone(), e.path.clone(), e.bytes))
        };
        let Some((id, path, bytes)) = victim else {
            break;
        };
        let _ = fs::remove_file(path);
        shared.cache.lock().unwrap().remove(&id);
        shared.ready.lock().unwrap().remove(&id);
        shared.cache_bytes.fetch_sub(bytes, Ordering::Relaxed);
        recompute_buffered(shared);
    }
}

/// 同步预热 MAP/密钥（通常很小，必须尽快可用）。
fn warm_keys_and_maps(shared: &Shared) {
    let ids: Vec<String> = {
        let resources = shared.resources.lock().unwrap();
        let ready = shared.ready.lock().unwrap();
        resources
            .iter()
            .filter(|(id, meta)| meta.start.is_none() && !ready.contains(*id))
            .map(|(id, _)| id.clone())
            .collect()
    };
    for id in ids {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let meta = shared.resources.lock().unwrap().get(&id).cloned();
        if let Some(meta) = meta {
            let _ = fetch_and_store(shared, &meta);
        }
    }
}

/// 异步预热时间线分片：直播贴 live edge，点播从开头。
fn warm_segments(shared: &Shared, n_segments: usize) {
    let ids: Vec<String> = {
        let timeline = shared.timeline.lock().unwrap();
        let ready = shared.ready.lock().unwrap();
        let live = shared.is_live.load(Ordering::Relaxed);
        let picked: Vec<&String> = if live {
            timeline.iter().rev().take(n_segments).collect()
        } else {
            timeline.iter().take(n_segments).collect()
        };
        picked
            .into_iter()
            .filter(|id| !ready.contains(*id))
            .cloned()
            .collect()
    };
    for id in ids {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let meta = shared.resources.lock().unwrap().get(&id).cloned();
        if let Some(meta) = meta {
            let _ = fetch_and_store(shared, &meta);
        }
    }
}

/// 直播：刷新 media playlist，更新时间线；media 入口则重写本地 index.m3u8。
fn maybe_refresh_live(shared: &Shared) {
    if !shared.is_live.load(Ordering::Relaxed) {
        return;
    }
    let interval = if shared.low_latency.load(Ordering::Relaxed) {
        LL_LIVE_REFRESH_INTERVAL
    } else {
        LIVE_REFRESH_INTERVAL
    };
    {
        let last = shared.last_live_refresh.lock().unwrap();
        if last.elapsed() < interval {
            return;
        }
    }

    let media_url = shared.media_url.lock().unwrap().clone();
    if media_url.is_empty() {
        return;
    }
    let Ok(text) = shared.client.get_text(&media_url) else {
        return;
    };
    let Ok(parsed) = parse_m3u8(&text, &media_url) else {
        return;
    };
    let Playlist::Media(media) = parsed else {
        return;
    };
    if media.segments.is_empty() {
        return;
    }
    if media.end_list {
        shared.is_live.store(false, Ordering::Relaxed);
    }
    shared
        .low_latency
        .store(media.low_latency, Ordering::Relaxed);

    let (new_resources, new_timeline) = build_resources(&media);
    {
        let mut resources = shared.resources.lock().unwrap();
        for (id, meta) in new_resources {
            resources.insert(id, meta);
        }
        *shared.timeline.lock().unwrap() = new_timeline;
    }
    recompute_buffered(shared);

    if shared.entry_is_media.load(Ordering::Relaxed) {
        let port = shared.port.load(Ordering::Relaxed) as u16;
        let body = rewrite_playlist_text(&text, &media_url, port);
        let _ = fs::write(&shared.entry_playlist_path, body.as_bytes());
        *shared.playlist_body.lock().unwrap() = body.into_bytes();
    }

    *shared.last_live_refresh.lock().unwrap() = Instant::now();
}

fn worker_loop(shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Relaxed) {
        maybe_refresh_live(&shared);

        if shared.yield_prefetch.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
            continue;
        }

        let live = shared.is_live.load(Ordering::Relaxed);
        let lookahead = if live {
            LIVE_LOOKAHEAD_SECS
        } else {
            LOOKAHEAD_SECS
        };
        let pos = *shared.position.lock().unwrap();
        let end = pos + lookahead;
        let wanted = {
            let timeline = shared.timeline.lock().unwrap();
            let resources = shared.resources.lock().unwrap();
            let ready = shared.ready.lock().unwrap();
            let mut ids = Vec::new();

            // 直播额外贴着时间线末尾预取，防止 position 尚未追上 live edge。
            if live {
                for id in timeline.iter().rev().take(PREFETCH_CONCURRENCY * 3) {
                    if !ready.contains(id) {
                        ids.push(id.clone());
                    }
                }
            }

            for id in timeline.iter() {
                let Some(meta) = resources.get(id) else {
                    continue;
                };
                let (Some(start), Some(duration)) = (meta.start, meta.duration) else {
                    continue;
                };
                let seg_end = start + duration;
                if seg_end < pos - 1.0 {
                    continue;
                }
                if start > end {
                    break;
                }
                if !ready.contains(id) && !ids.contains(id) {
                    ids.push(id.clone());
                }
                if ids.len() >= PREFETCH_CONCURRENCY * 4 {
                    break;
                }
            }
            ids
        };

        if wanted.is_empty() {
            thread::sleep(Duration::from_millis(250));
            continue;
        }

        let mut handles = Vec::new();
        for id in wanted.into_iter().take(PREFETCH_CONCURRENCY) {
            if shared.stop.load(Ordering::Relaxed)
                || shared.yield_prefetch.load(Ordering::Relaxed)
            {
                break;
            }
            let s = shared.clone();
            handles.push(thread::spawn(move || {
                let meta = s.resources.lock().unwrap().get(&id).cloned();
                if let Some(meta) = meta {
                    let _ = fetch_and_store(&s, &meta);
                }
            }));
        }
        for h in handles {
            let _ = h.join();
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_id_stable() {
        let a = resource_id("https://a/x.ts", None);
        let b = resource_id("https://a/x.ts", None);
        assert_eq!(a, b);
        let c = resource_id(
            "https://a/x.ts",
            Some(ByteRange {
                offset: 0,
                length: 10,
            }),
        );
        assert_ne!(a, c);
    }

    #[test]
    fn rewrite_keeps_tags_and_rewrites_uris() {
        let raw = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n#EXT-X-ENDLIST\n";
        let out = rewrite_playlist_text(raw, "https://example.com/live/index.m3u8", 18080);
        assert!(out.contains("#EXT-X-MEDIA-SEQUENCE:0"));
        assert!(out.contains("#EXT-X-TARGETDURATION:4"));
        assert!(out.contains("http://127.0.0.1:18080/c/"));
        assert!(out.contains(".ts"));
        assert!(!out.contains("\nseg0.ts\n"));
        assert!(out.contains("#EXT-X-ENDLIST"));
    }

    #[test]
    fn http_path_accepts_absolute_form() {
        assert_eq!(
            http_request_path("http://127.0.0.1:9/c/abc.ts"),
            "/c/abc.ts"
        );
        assert_eq!(http_request_path("/playlist.m3u8"), "/playlist.m3u8");
        assert_eq!(cache_id_from_path("/c/deadbeef01234567.m4s"), Some("deadbeef01234567"));
    }
}

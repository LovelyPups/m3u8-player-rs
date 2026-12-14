//! m3u8 解析（DESIGN §5.5 第 1 步）：media playlist、master variant、
//! `EXT-X-KEY`（AES-128）、`EXT-X-BYTERANGE`、`EXT-X-MAP`。
//!
//! 相对原版 `parseM3U8` 修复的缺陷（DESIGN §2.3）：
//! - master playlist 递归选择最高带宽 variant（原版把 master 的 `#` 行丢掉后
//!   找不到任何分片）；
//! - 记录 `EXT-X-KEY` 并用 AES-128-CBC 解密（原版直接拼接密文，产物无法播放）；
//! - 支持字节范围分片与 fMP4 初始化段（`EXT-X-MAP`）。

use std::collections::HashMap;

use url::Url;

/// 分片字节范围（`EXT-X-BYTERANGE`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

impl ByteRange {
    /// Range 头的右端点（含）。
    pub fn end_inclusive(self) -> u64 {
        self.offset + self.length.saturating_sub(1)
    }
}

/// AES-128-CBC 密钥。`iv` 为空时按 HLS 规范用媒体序号补齐。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aes128Key {
    pub uri: String,
    pub iv: Option<[u8; 16]>,
}

/// 一个媒体分片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub url: String,
    pub byte_range: Option<ByteRange>,
    /// `None` 表示该分片未加密。
    pub key: Option<Aes128Key>,
    /// `#EXTINF` 时长（毫秒；保留整数以便 `Eq`）。
    pub duration_ms: u64,
}

/// media playlist。
#[derive(Debug, Clone, Default)]
pub struct MediaPlaylist {
    pub segments: Vec<Segment>,
    /// fMP4 初始化段（`EXT-X-MAP`），合并时置于最前。
    pub init: Option<Segment>,
    /// 是否含 `EXT-X-ENDLIST`（点播终态；直播流无此项）。
    pub end_list: bool,
    /// 含 `EXT-X-PART` / `PART-HOLD-BACK` 时视为低延迟 HLS。
    pub low_latency: bool,
    /// `EXT-X-TARGETDURATION`（秒）；直播刷新节奏参考。
    pub target_duration_secs: f64,
    /// `EXT-X-SERVER-CONTROL:PART-HOLD-BACK`（秒）。
    pub part_hold_back_secs: Option<f64>,
}

/// master playlist 中的一个变体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub url: String,
    pub bandwidth: u64,
    /// `RESOLUTION=WxH`；缺失时为 0。
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub enum Playlist {
    Master(Vec<Variant>),
    Media(MediaPlaylist),
}

impl Playlist {
    /// 最高带宽变体（master 自动选清修复）。
    #[allow(dead_code)]
    pub fn best_variant(&self) -> Option<&Variant> {
        match self {
            Playlist::Master(variants) => variants.iter().max_by_key(|v| v.bandwidth),
            Playlist::Media(_) => None,
        }
    }
}

/// 解析 m3u8 文本。`base_url` 用于解析相对 URI（通常是 playlist 自身的 URL）。
pub fn parse(text: &str, base_url: &str) -> Result<Playlist, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut is_master = false;
    let mut variants = Vec::new();
    let mut segments = Vec::new();
    let mut init = None;
    let mut end_list = false;
    let mut low_latency = false;
    let mut target_duration_secs = 0.0;
    let mut part_hold_back_secs = None;

    // 解析过程中的暂存状态
    let mut pending_variant: Option<(u64, u32, u32)> = None;
    let mut pending_range: Option<(u64, Option<u64>)> = None;
    let mut pending_duration_ms: u64 = 0;
    let mut current_key: Option<Aes128Key> = None;
    let mut media_sequence: u64 = 0;
    let mut segment_index: u64 = 0;
    // `EXT-X-BYTERANGE` 省略偏移时接在上一个分片之后（仅限同一资源）。
    let mut last_range_url: Option<String> = None;
    let mut last_range_end: u64 = 0;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let dur = rest
                .split(',')
                .next()
                .unwrap_or("0")
                .trim()
                .parse::<f64>()
                .unwrap_or(0.0)
                .max(0.0);
            pending_duration_ms = (dur * 1000.0).round() as u64;
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target_duration_secs = rest.trim().parse::<f64>().unwrap_or(0.0).max(0.0);
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-SERVER-CONTROL:") {
            let attrs = parse_attrs(rest);
            if let Some(v) = attrs
                .get("PART-HOLD-BACK")
                .and_then(|s| s.parse::<f64>().ok())
            {
                part_hold_back_secs = Some(v.max(0.0));
                low_latency = true;
            }
            if attrs.contains_key("CAN-BLOCK-RELOAD") {
                low_latency = true;
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-PART:") {
            // LL-HLS partial segment：并入时间线，缩短直播起播/刷新粒度。
            let attrs = parse_attrs(rest);
            let Some(uri) = attrs.get("URI") else {
                continue;
            };
            let dur = attrs
                .get("DURATION")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
                .max(0.0);
            let byte_range = attrs.get("BYTERANGE").and_then(|r| {
                let mut it = r.splitn(2, '@');
                let length = it.next()?.trim().parse().ok()?;
                let offset = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                Some(ByteRange { offset, length })
            });
            let sequence = media_sequence + segment_index;
            let key = current_key.as_ref().map(|k| Aes128Key {
                uri: k.uri.clone(),
                iv: k.iv.or(Some(sequence_iv(sequence))),
            });
            segments.push(Segment {
                url: resolve(base_url, uri),
                byte_range,
                key,
                duration_ms: (dur * 1000.0).round() as u64,
            });
            segment_index += 1;
            low_latency = true;
            continue;
        }

        if line.starts_with("#EXT-X-PRELOAD-HINT:") {
            low_latency = true;
            // 预取层可后续按 HINT 拉下一 PART；解析侧先标记 LL。
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            is_master = true;
            let attrs = parse_attrs(rest);
            let bandwidth = attrs
                .get("BANDWIDTH")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let (width, height) = attrs
                .get("RESOLUTION")
                .and_then(|r| {
                    let mut it = r.splitn(2, 'x');
                    let w = it.next()?.parse().ok()?;
                    let h = it.next()?.parse().ok()?;
                    Some((w, h))
                })
                .unwrap_or((0, 0));
            pending_variant = Some((bandwidth, width, height));
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence = rest.trim().parse().unwrap_or(0);
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_attrs(rest);
            match attrs.get("METHOD").map(String::as_str) {
                Some("NONE") | None => current_key = None,
                Some("AES-128") => {
                    let uri = attrs
                        .get("URI")
                        .ok_or_else(|| "AES-128 密钥缺少 URI".to_string())?;
                    let iv = attrs.get("IV").and_then(|v| parse_iv(v));
                    current_key = Some(Aes128Key {
                        uri: resolve(base_url, uri),
                        iv,
                    });
                }
                Some(other) => {
                    return Err(format!("不支持的加密方式 {other}（仅支持 AES-128）"));
                }
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_attrs(rest);
            if let Some(uri) = attrs.get("URI") {
                let byte_range = attrs.get("BYTERANGE").and_then(|r| {
                    let mut it = r.splitn(2, '@');
                    let length = it.next()?.trim().parse().ok()?;
                    let offset = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                    Some(ByteRange { offset, length })
                });
                init = Some(Segment {
                    url: resolve(base_url, uri),
                    byte_range,
                    key: current_key.as_ref().map(|k| Aes128Key {
                        uri: k.uri.clone(),
                        iv: k.iv.or(Some(sequence_iv(media_sequence))),
                    }),
                    duration_ms: 0,
                });
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            let mut it = rest.trim().splitn(2, '@');
            if let Some(length) = it.next().and_then(|v| v.trim().parse::<u64>().ok()) {
                let offset = it.next().and_then(|v| v.trim().parse::<u64>().ok());
                pending_range = Some((length, offset));
            }
            continue;
        }

        if line.starts_with('#') {
            if line == "#EXT-X-ENDLIST" {
                end_list = true;
            }
            continue;
        }

        // 以下是 URI 行
        let url = resolve(base_url, line);

        if let Some((bandwidth, width, height)) = pending_variant.take() {
            variants.push(Variant {
                url,
                bandwidth,
                width,
                height,
            });
            continue;
        }

        let byte_range = pending_range.take().map(|(length, offset)| {
            let offset = match offset {
                Some(offset) => offset,
                None => {
                    if last_range_url.as_deref() == Some(url.as_str()) {
                        last_range_end
                    } else {
                        0
                    }
                }
            };
            let range = ByteRange { offset, length };
            last_range_url = Some(url.clone());
            last_range_end = range.offset + range.length;
            range
        });

        let sequence = media_sequence + segment_index;
        let key = current_key.as_ref().map(|k| Aes128Key {
            uri: k.uri.clone(),
            iv: k.iv.or(Some(sequence_iv(sequence))),
        });
        segments.push(Segment {
            url,
            byte_range,
            key,
            duration_ms: std::mem::take(&mut pending_duration_ms),
        });
        segment_index += 1;
    }

    if is_master {
        Ok(Playlist::Master(variants))
    } else {
        Ok(Playlist::Media(MediaPlaylist {
            segments,
            init,
            end_list,
            low_latency,
            target_duration_secs,
            part_hold_back_secs,
        }))
    }
}

/// `EXT-X-KEY` 属性串解析（逗号分隔、引号内逗号不切分）。
fn parse_attrs(input: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut items = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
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
        if let Some((key, value)) = item.split_once('=') {
            out.insert(
                key.trim().to_ascii_uppercase(),
                value.trim().trim_matches('"').to_string(),
            );
        }
    }
    out
}

/// 12 字节十六进制 IV（可带 `0x`）→ 16 字节大端。
fn parse_iv(value: &str) -> Option<[u8; 16]> {
    let hex = value.trim();
    let hex = hex
        .strip_prefix("0x")
        .or_else(|| hex.strip_prefix("0X"))
        .unwrap_or(hex);
    if hex.is_empty() || hex.len() > 32 || hex.len() % 2 != 0 {
        return None;
    }
    let mut bytes = [0u8; 16];
    let start = 16 - hex.len() / 2;
    for i in 0..hex.len() / 2 {
        bytes[start + i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// 无显式 IV 时按 HLS 规范用媒体序号生成 IV。
fn sequence_iv(sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

/// 相对 URI 解析：优先按 URL 语义，失败时退回字符串拼接（与原版一致）。
fn resolve(base: &str, uri: &str) -> String {
    if let Ok(base) = Url::parse(base)
        && let Ok(joined) = base.join(uri)
    {
        return joined.to_string();
    }
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }
    match base.rfind('/') {
        Some(ix) => format!("{}{}", &base[..=ix], uri),
        None => uri.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://example.com/live/index.m3u8";

    #[test]
    fn parses_media_playlist_with_relative_and_absolute_uris() {
        let text = "#EXTM3U\n#EXTINF:4,\nseg0.ts\n#EXTINF:4,\n/sub/seg1.ts\n#EXTINF:4,\nhttps://cdn.example.com/seg2.ts\n#EXT-X-ENDLIST\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        assert_eq!(media.segments.len(), 3);
        assert_eq!(media.segments[0].url, "https://example.com/live/seg0.ts");
        assert_eq!(media.segments[1].url, "https://example.com/sub/seg1.ts");
        assert_eq!(media.segments[2].url, "https://cdn.example.com/seg2.ts");
        assert_eq!(media.segments[0].duration_ms, 4000);
        assert!(media.end_list);
    }

    #[test]
    fn master_playlist_picks_highest_bandwidth() {
        let text = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nlow.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080\nhigh.m3u8\n";
        let Playlist::Master(variants) = parse(text, BASE).unwrap() else {
            panic!("expected master playlist");
        };
        assert_eq!(variants.len(), 2);
        let best = parse(text, BASE).unwrap().best_variant().cloned().unwrap();
        assert_eq!(best.url, "https://example.com/live/high.m3u8");
        assert_eq!(best.bandwidth, 2_500_000);
        assert_eq!(best.width, 1920);
        assert_eq!(best.height, 1080);
    }

    #[test]
    fn parses_ll_hls_parts() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.5\n\
            #EXT-X-PART:DURATION=0.5,URI=\"p0.1.mp4\"\n\
            #EXT-X-PART:DURATION=0.5,URI=\"p0.2.mp4\"\n\
            #EXTINF:4,\nseg0.mp4\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media");
        };
        assert!(media.low_latency);
        assert_eq!(media.part_hold_back_secs, Some(1.5));
        assert!(media.segments.len() >= 2);
        assert_eq!(media.segments[0].duration_ms, 500);
    }

    #[test]
    fn parses_aes128_key_with_explicit_iv() {
        let text = "#EXTM3U\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0123456789ABCDEF0123456789ABCDEF\n\
            #EXTINF:4,\nseg0.ts\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        let key = media.segments[0].key.as_ref().unwrap();
        assert_eq!(key.uri, "https://example.com/live/key.bin");
        assert_eq!(
            key.iv.unwrap(),
            [
                0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x01, 0x23, 0x45, 0x67, 0x89,
                0xAB, 0xCD, 0xEF
            ]
        );
    }

    #[test]
    fn missing_iv_uses_media_sequence_plus_index() {
        let text = "#EXTM3U\n\
            #EXT-X-MEDIA-SEQUENCE:7\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
            #EXTINF:4,\nseg0.ts\n#EXTINF:4,\nseg1.ts\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        let iv0 = media.segments[0].key.as_ref().unwrap().iv.unwrap();
        let iv1 = media.segments[1].key.as_ref().unwrap().iv.unwrap();
        assert_eq!(u64::from_be_bytes(iv0[8..].try_into().unwrap()), 7);
        assert_eq!(u64::from_be_bytes(iv1[8..].try_into().unwrap()), 8);
    }

    #[test]
    fn key_method_none_resets_encryption() {
        let text = "#EXTM3U\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:4,\nseg0.ts\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:4,\nseg1.ts\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        assert!(media.segments[0].key.is_some());
        assert!(media.segments[1].key.is_none());
    }

    #[test]
    fn byte_range_offsets_accumulate_for_same_url() {
        let text = "#EXTM3U\n\
            #EXTINF:4,\n#EXT-X-BYTERANGE:100@0\nall.ts\n\
            #EXTINF:4,\n#EXT-X-BYTERANGE:200\nall.ts\n\
            #EXTINF:4,\n#EXT-X-BYTERANGE:50@1000\nall.ts\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        assert_eq!(media.segments[0].byte_range, Some(ByteRange { offset: 0, length: 100 }));
        assert_eq!(media.segments[1].byte_range, Some(ByteRange { offset: 100, length: 200 }));
        assert_eq!(media.segments[2].byte_range, Some(ByteRange { offset: 1000, length: 50 }));
    }

    #[test]
    fn parses_ext_x_map_init_segment() {
        let text = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4,\nseg0.m4s\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        let init = media.init.as_ref().unwrap();
        assert_eq!(init.url, "https://example.com/live/init.mp4");
    }

    #[test]
    fn rejects_non_aes_encryption() {
        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\"\n#EXTINF:4,\nseg0.ts\n";
        let err = parse(text, BASE).unwrap_err();
        assert!(err.contains("SAMPLE-AES"), "{err}");
    }

    #[test]
    fn handles_crlf_and_bom() {
        let text = "\u{feff}#EXTM3U\r\n#EXTINF:4,\r\nseg0.ts\r\n";
        let Playlist::Media(media) = parse(text, BASE).unwrap() else {
            panic!("expected media playlist");
        };
        assert_eq!(media.segments.len(), 1);
        assert_eq!(media.segments[0].url, "https://example.com/live/seg0.ts");
    }

    #[test]
    fn attributes_ignore_commas_inside_quotes() {
        let attrs = parse_attrs("METHOD=AES-128,URI=\"a,b.bin\",IV=0x00");
        assert_eq!(attrs.get("URI").unwrap(), "a,b.bin");
    }
}

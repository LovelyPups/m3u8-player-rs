//! 播放列表 txt 解析（对应原版 main.js `open-file-dialog` 的解析逻辑）。
//!
//! 原版规则：
//! - 按行解析 `名称,url`；
//! - 仅保留 url 含 `.m3u8` 的行；
//! - 名称为空时显示 `Unknown`。
//!
//! 与原版保持一致的行为细节：
//! - `split(',')` 取第 0、1 段（字段内含逗号时按原版同样截断）；
//! - 无逗号的行 url 为空，必然被过滤；
//! - 大小写敏感的 `.m3u8` 匹配（等价 JS 的 `String.includes`）。
#![allow(dead_code)]

/// 播放列表条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEntry {
    pub name: String,
    pub url: String,
}

/// 解析 txt 内容为播放列表。
///
/// 每行格式 `名称,url`，空行跳过，仅保留 url 含 `.m3u8` 的条目。
pub fn parse_playlist_txt(content: &str) -> Vec<VideoEntry> {
    // 去掉 UTF-8 BOM（JS readFileSync 会保留 BOM 并混入第一行名称，此处顺手修复）
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);

    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(parse_line)
        .collect()
}

fn parse_line(line: &str) -> Option<VideoEntry> {
    let fields: Vec<&str> = line.split(',').collect();
    let name = fields
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown");
    let url = fields.get(1).map(|s| s.trim()).unwrap_or("");

    if url.contains(".m3u8") {
        Some(VideoEntry {
            name: name.to_string(),
            url: url.to_string(),
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_lines() {
        let content = "视频A,http://example.com/a/index.m3u8\n视频B,http://example.com/b.m3u8\n";
        let entries = parse_playlist_txt(content);
        assert_eq!(
            entries,
            vec![
                VideoEntry {
                    name: "视频A".into(),
                    url: "http://example.com/a/index.m3u8".into()
                },
                VideoEntry {
                    name: "视频B".into(),
                    url: "http://example.com/b.m3u8".into()
                },
            ]
        );
    }

    #[test]
    fn skips_empty_lines_and_non_m3u8() {
        let content = "\n\n普通网页,http://example.com/page.html\n本地文件,C:\\video.mp4\n有效,http://x.com/1.m3u8\n";
        let entries = parse_playlist_txt(content);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "有效");
    }

    #[test]
    fn line_without_comma_is_dropped() {
        // 原版：无逗号 → url 为空 → 不含 .m3u8 → 过滤
        assert!(parse_playlist_txt("只有名称没有链接").is_empty());
    }

    #[test]
    fn empty_name_falls_back_to_unknown() {
        let entries = parse_playlist_txt(",http://example.com/x.m3u8\n");
        assert_eq!(entries[0].name, "Unknown");
    }

    #[test]
    fn name_with_spaces_is_trimmed() {
        let entries = parse_playlist_txt("  名称 , http://example.com/x.m3u8 \n");
        assert_eq!(entries[0].name, "名称");
        assert_eq!(entries[0].url, "http://example.com/x.m3u8");
    }

    #[test]
    fn handles_crlf_and_bom() {
        let content = "\u{feff}第一条,http://example.com/1.m3u8\r\n第二条,http://example.com/2.m3u8\r\n";
        let entries = parse_playlist_txt(content);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "第一条");
        assert_eq!(entries[1].name, "第二条");
    }

    #[test]
    fn m3u8_match_is_case_sensitive_like_js() {
        // JS String.includes 大小写敏感，原版 .M3U8 不会被收录（保持一致）
        assert!(parse_playlist_txt("大写,http://x.com/A.M3U8").is_empty());
    }

    #[test]
    fn comma_in_url_truncated_like_original() {
        // 原版 split(',') 只取 p[1]，url 中逗号后的内容被截断（行为对齐）
        let entries = parse_playlist_txt("名称,http://x.com/a.m3u8,extra\n");
        assert_eq!(entries[0].url, "http://x.com/a.m3u8");
    }
}

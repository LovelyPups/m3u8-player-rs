//! M1 应用状态（纯逻辑，可单测，不依赖 GPUI）。
//!
//! 覆盖 DESIGN §5.2（播放列表）与 §5.3（URL 播放）的行为规格，
//! 删除索引修正逻辑与原 React 版 `App.jsx handleDeleteVideo` 一致。

use std::time::{SystemTime, UNIX_EPOCH};

use crate::player::TimeRange;
use crate::playlist::{VideoEntry, parse_playlist_txt};

/// 删除条目后的播放处置（DESIGN §5.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteEffect {
    /// 当前播放不受影响（删除的是当前项之后的条目，或未在播放列表项）。
    None,
    /// 当前索引发生变化，重新加载播放（原 React 版会因索引变化重启播放）。
    Replay,
    /// 列表已空，停止播放。
    Stop,
}

/// URL 播放结果（DESIGN §5.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlPlayResult {
    /// 校验通过并开始播放。
    Started,
    /// 输入为空（原版静默返回）。
    Empty,
    /// 不含 `.m3u8`（原版 alert「请输入有效的 m3u8 链接」）。
    Invalid,
}

/// 当前播放源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackSource {
    /// 未播放。
    None,
    /// 播放列表中的条目（索引指向 `items`）。
    Item(usize),
    /// 手动输入的 URL（不进列表，名称为 `手动输入_<时间戳>`）。
    Url(VideoEntry),
}

impl PlaybackSource {
    /// 若当前播放列表项，返回其在 `items` 中的索引。
    pub fn item_index(&self) -> Option<usize> {
        match self {
            PlaybackSource::Item(ix) => Some(*ix),
            _ => None,
        }
    }
}

/// 底部栏 toast 类型（颜色见 DESIGN §5.1：成功 #4caf50 / 失败 #f44336）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    /// 成功（下载/缓存完成）
    Success,
    Error,
    /// 警告/提示（保留：原版 alert 类提示与后续设置项）。
    #[allow(dead_code)]
    Info,
    /// 进行中（带 spinner，绿色，对齐原版 .dl-toast）。
    Progress,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
}

/// 应用状态（原版 allVideos / currentIndex / 播放状态的合并）。
#[derive(Debug)]
pub struct AppState {
    /// 播放列表（打开 txt 载入，全量替换）。
    pub items: Vec<VideoEntry>,
    /// 搜索词（小写 includes 过滤）。
    pub query: String,
    /// 播放列表显示顺序：false=原始顺序，true=倒序（侧栏「排序」切换）。
    pub reversed: bool,
    /// 当前播放源。
    pub source: PlaybackSource,
    /// 侧栏 Tab：0=播放列表，1=下载。
    pub tab: usize,
    pub playing: bool,
    /// 播放进度（秒）。
    pub position: f64,
    /// 总时长（秒）。直播为 0，此时 `is_live` 为 true。
    pub duration: f64,
    /// 是否直播流（引擎上报 duration 为 None）。
    pub is_live: bool,
    /// 音量 0..1（步长 0.1，与原版一致）。
    pub volume: f32,
    /// 底部栏 toast。
    pub toast: Option<Toast>,
    /// 预取已缓冲区间（秒；进度条浅色层）。
    pub buffered_ranges: Vec<TimeRange>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            query: String::new(),
            reversed: false,
            source: PlaybackSource::None,
            tab: 0,
            playing: false,
            position: 0.0,
            duration: 0.0,
            is_live: false,
            volume: 1.0,
            toast: None,
            buffered_ranges: Vec::new(),
        }
    }

    /// 搜索过滤后的**原始索引**（`name.to_lowercase().contains(query)`）。
    /// 「排序」开启时在过滤结果上倒序，不改变底层 `items` 与当前播放索引。
    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.query.to_lowercase();
        let mut indices: Vec<usize> = if q.is_empty() {
            (0..self.items.len()).collect()
        } else {
            self.items
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.name.to_lowercase().contains(&q))
                .map(|(ix, _)| ix)
                .collect()
        };
        if self.reversed {
            indices.reverse();
        }
        indices
    }

    /// 过滤后的条目数（不分配 Vec；供虚拟列表 `item_sizes` 定长，见 playlist_tab.rs）。
    pub fn filtered_count(&self) -> usize {
        let q = self.query.to_lowercase();
        if q.is_empty() {
            return self.items.len();
        }
        self.items
            .iter()
            .filter(|entry| entry.name.to_lowercase().contains(&q))
            .count()
    }

        /// 全量替换列表。导入后**不自动播放**（用户要求）：`source` 置 `None`、`playing` 置
    /// `false`，画面区回到占位状态，由用户点击列表项时才 `play_at` 播放。
    /// （原版 `openBtn` 曾 `playVideo(0)` 自动播首条，此处按用户反馈改为不播。）
    pub fn load_entries(&mut self, entries: Vec<VideoEntry>) {
        self.items = entries;
        self.position = 0.0;
        self.source = PlaybackSource::None;
        self.playing = false;
        self.toast = None;
    }

    /// 从 txt 内容载入。解析结果为空时保持现有列表不变（与原版
    /// `if (loaded && loaded.length)` 一致），返回是否成功载入。
    pub fn load_playlist_txt(&mut self, content: &str) -> bool {
        let entries = parse_playlist_txt(content);
        if entries.is_empty() {
            return false;
        }
        self.load_entries(entries);
        true
    }

    /// 点击列表项切换播放（原始索引）。
    pub fn play_at(&mut self, index: usize) {
        if index >= self.items.len() {
            return;
        }
        self.source = PlaybackSource::Item(index);
        self.playing = true;
        self.position = 0.0;
        // 原版 playVideo 清空下载 toast
        self.toast = None;
    }

    /// URL 播放（DESIGN §5.3）：不进列表，名称 `手动输入_<毫秒时间戳>`。
    pub fn play_url(&mut self, raw: &str) -> UrlPlayResult {
        let url = raw.trim();
        if url.is_empty() {
            return UrlPlayResult::Empty;
        }
        if !url.contains(".m3u8") {
            return UrlPlayResult::Invalid;
        }
        let name = format!("手动输入_{}", timestamp_ms());
        self.source = PlaybackSource::Url(VideoEntry {
            name,
            url: url.to_string(),
        });
        self.playing = true;
        self.position = 0.0;
        self.toast = None;
        UrlPlayResult::Started
    }

    /// 删除条目并修正当前索引，返回播放处置。
    ///
    /// 与原 React 版一致：
    /// - 删的是当前项之后 → 当前不动（`None`）；
    /// - 删的是当前项之前 → 索引前移，且因索引变化重启播放（`Replay`）；
    /// - 删的是当前项 → 播现在位于该索引的下一条；若当前已是最后一项则收敛到末尾；
    /// - 列表删空 → 停止播放（`Stop`）；
    /// - 当前为 URL 播放 / 未播放 → 仅移除条目（`None`）。
    pub fn delete(&mut self, index: usize) -> DeleteEffect {
        if index >= self.items.len() {
            return DeleteEffect::None;
        }
        self.items.remove(index);
        let new_len = self.items.len();

        let Some(current) = self.source.item_index() else {
            return DeleteEffect::None;
        };

        if current >= new_len {
            // 越界（含删空）：收敛到末尾，列表为空则停止
            if new_len == 0 {
                self.source = PlaybackSource::None;
                self.playing = false;
                self.position = 0.0;
                DeleteEffect::Stop
            } else {
                self.source = PlaybackSource::Item(new_len - 1);
                self.playing = true;
                self.position = 0.0;
                DeleteEffect::Replay
            }
        } else if index < current {
            // 删除在当前项之前：索引前移（原 React 版索引变化会重启播放）
            self.source = PlaybackSource::Item(current - 1);
            self.playing = true;
            self.position = 0.0;
            DeleteEffect::Replay
        } else if index == current {
            // 删除当前项：播放现在位于该索引的条目
            self.source = PlaybackSource::Item(current);
            self.playing = true;
            self.position = 0.0;
            DeleteEffect::Replay
        } else {
            DeleteEffect::None
        }
    }

    /// 上一个（边界禁用由 `can_prev` 表达）。
    pub fn prev(&mut self) {
        if let PlaybackSource::Item(current) = self.source
            && current > 0
        {
            self.play_at(current - 1);
        }
    }

    /// 下一个。
    pub fn next(&mut self) {
        if let PlaybackSource::Item(current) = self.source
            && current + 1 < self.items.len()
        {
            self.play_at(current + 1);
        }
    }

    pub fn can_prev(&self) -> bool {
        matches!(self.source, PlaybackSource::Item(current) if current > 0)
    }

    pub fn can_next(&self) -> bool {
        matches!(
            self.source,
            PlaybackSource::Item(current) if current + 1 < self.items.len()
        )
    }

    /// 播放/暂停（无播放源时禁用，与原版 `disabled={currentIndex < 0}` 一致）。
    pub fn toggle_play(&mut self) {
        if matches!(self.source, PlaybackSource::None) {
            return;
        }
        self.playing = !self.playing;
    }

    /// 拖动/点击进度（秒），夹取到 [0, duration]；直播忽略。
    pub fn seek(&mut self, seconds: f64) {
        if matches!(self.source, PlaybackSource::None) || self.is_live {
            return;
        }
        self.position = seconds.clamp(0.0, self.duration);
    }

    /// 1s 占位时钟：推进进度；到尾停止。
    ///
    /// M2 之后由引擎 Position 事件驱动，此方法仅保留给单元测试。
    #[allow(dead_code)]
    pub fn tick(&mut self) {
        if !self.playing || matches!(self.source, PlaybackSource::None) || self.is_live {
            return;
        }
        self.position += 1.0;
        if self.position >= self.duration {
            self.position = self.duration;
            self.playing = false;
        }
    }

    /// 底部栏显示名（DESIGN §5.1：`name.is_some() || toast.is_some()` 时显示）。
    pub fn bottom_bar_visible(&self) -> bool {
        self.current_name().is_some() || self.toast.is_some()
    }

    pub fn current_name(&self) -> Option<String> {
        match &self.source {
            PlaybackSource::None => None,
            PlaybackSource::Item(ix) => self.items.get(*ix).map(|entry| entry.name.clone()),
            PlaybackSource::Url(entry) => Some(entry.name.clone()),
        }
    }

    /// 当前播放 URL（下载/缓存按钮用，原版 currentPlayUrl；M3 接入）。
    pub fn current_url(&self) -> Option<String> {
        match &self.source {
            PlaybackSource::None => None,
            PlaybackSource::Item(ix) => self.items.get(*ix).map(|entry| entry.url.clone()),
            PlaybackSource::Url(entry) => Some(entry.url.clone()),
        }
    }

    pub fn show_toast(&mut self, message: impl Into<String>, kind: ToastKind) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
        });
    }

    #[allow(dead_code)]
    pub fn clear_toast(&mut self) {
        self.toast = None;
    }
}

/// `m:ss` 格式（与原版 formatTime 一致，分钟不进位到小时）。
pub fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// 毫秒时间戳（等价原版 `Date.now()`）。
fn timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(n: usize) -> Vec<VideoEntry> {
        (0..n)
            .map(|i| VideoEntry {
                name: format!("视频{i}"),
                url: format!("http://example.com/{i}.m3u8"),
            })
            .collect()
    }

    fn loaded(n: usize) -> AppState {
        let mut state = AppState::new();
        state.load_entries(entries(n));
        // 测试夹具语义：载入后已选中并播放首条（模拟用户点击）。
        // `load_entries` 本身不自动播放（用户要求），故此处显式 play_at。
        state.play_at(0);
        state
    }

    #[test]
    fn load_entries_does_not_auto_play() {
        let mut state = AppState::new();
        state.load_entries(entries(3));
        assert_eq!(state.source, PlaybackSource::None);
        assert!(!state.playing);
        assert_eq!(state.position, 0.0);
        assert!(state.current_name().is_none());
    }

    #[test]
    fn load_empty_stops() {
        let mut state = loaded(2);
        state.load_entries(Vec::new());
        assert_eq!(state.source, PlaybackSource::None);
        assert!(!state.playing);
        assert!(state.current_name().is_none());
    }

    #[test]
    fn load_playlist_txt_guards_empty_parse() {
        let mut state = loaded(2);
        // 无有效 m3u8 行 → 不替换（与原版一致）
        assert!(!state.load_playlist_txt("备注,不是视频\n\n"));
        assert_eq!(state.items.len(), 2);

        assert!(state.load_playlist_txt("甲,http://a/1.m3u8\n乙,http://a/2.m3u8\n"));
        assert_eq!(state.items.len(), 2);
        assert_eq!(state.items[0].name, "甲");
        // 导入后不自动播放（用户要求）：source 置 None
        assert_eq!(state.source, PlaybackSource::None);
        assert!(!state.playing);
    }

    #[test]
    fn filtered_is_case_insensitive() {
        let mut state = AppState::new();
        state.load_entries(vec![
            VideoEntry {
                name: "Alpha Movie".into(),
                url: "http://a/1.m3u8".into(),
            },
            VideoEntry {
                name: "beta电影".into(),
                url: "http://a/2.m3u8".into(),
            },
        ]);
        assert_eq!(state.filtered_indices(), vec![0, 1]);

        state.query = "ALPHA".into();
        assert_eq!(state.filtered_indices(), vec![0]);

        state.query = "电影".into();
        assert_eq!(state.filtered_indices(), vec![1]);

        state.query = "zzz".into();
        assert!(state.filtered_indices().is_empty());
    }

    /// 大列表回归：`filtered_indices` 必须返回全部条目（驱动虚拟列表 `item_sizes` 长度，
    /// 见 playlist_tab.rs——若只传 1 个 size，整个列表只渲染第 1 条）。
    #[test]
    fn filtered_count_matches_items_for_large_list() {
        let mut state = AppState::new();
        let entries: Vec<VideoEntry> = (0..73536)
            .map(|i| VideoEntry {
                name: format!("测试视频{i}"),
                url: format!("https://example.com/v{i}.m3u8"),
            })
            .collect();
        state.load_entries(entries);
        assert_eq!(state.items.len(), 73536);
        // 空查询：全量（filtered_count 与 filtered_indices 一致，不分配 Vec）
        assert_eq!(state.filtered_count(), 73536);
        assert_eq!(state.filtered_indices().len(), 73536);
        // 有查询：只匹配子集
        state.query = "测试视频5".into();
        assert_eq!(state.filtered_count(), state.filtered_indices().len());
        let n = state.filtered_count();
        assert!(n >= 1 && n < 73536, "匹配数应大于0且小于总数, got {n}");
    }

    #[test]
    fn play_url_results() {
        let mut state = AppState::new();
        assert_eq!(state.play_url("   "), UrlPlayResult::Empty);
        assert_eq!(state.play_url("http://x/live.flv"), UrlPlayResult::Invalid);

        assert_eq!(
            state.play_url("  http://x/live.m3u8  "),
            UrlPlayResult::Started
        );
        match &state.source {
            PlaybackSource::Url(entry) => {
                assert!(entry.name.starts_with("手动输入_"));
                assert_eq!(entry.url, "http://x/live.m3u8");
            }
            other => panic!("expected Url, got {other:?}"),
        }
        assert!(state.playing);
        // URL 播放不进列表
        assert!(state.items.is_empty());
    }

    #[test]
    fn delete_after_current_keeps_index() {
        let mut state = loaded(4);
        state.play_at(1);
        assert_eq!(state.delete(2), DeleteEffect::None);
        assert_eq!(state.source, PlaybackSource::Item(1));
        assert_eq!(state.items.len(), 3);
    }

    #[test]
    fn delete_before_current_shifts_index() {
        let mut state = loaded(4);
        state.play_at(2);
        assert_eq!(state.delete(0), DeleteEffect::Replay);
        // 索引前移，同一视频继续播（原版 newIndex--，仍是「视频2」）
        assert_eq!(state.source, PlaybackSource::Item(1));
        assert_eq!(state.current_name().as_deref(), Some("视频2"));
        assert!(state.playing);
    }

    #[test]
    fn delete_current_plays_next() {
        let mut state = loaded(3);
        state.play_at(1);
        assert_eq!(state.delete(1), DeleteEffect::Replay);
        // 现位于该索引的是原「视频2」
        assert_eq!(state.source, PlaybackSource::Item(1));
        assert_eq!(state.current_name().as_deref(), Some("视频2"));
    }

    #[test]
    fn delete_current_last_converges_to_end() {
        let mut state = loaded(3);
        state.play_at(2);
        assert_eq!(state.delete(2), DeleteEffect::Replay);
        // 当前项被删且越界 → 收敛到新末尾（原版 newIndex >= length → length-1）
        assert_eq!(state.source, PlaybackSource::Item(1));
        assert_eq!(state.current_name().as_deref(), Some("视频1"));
    }

    #[test]
    fn delete_last_item_stops() {
        let mut state = loaded(1);
        assert_eq!(state.delete(0), DeleteEffect::Stop);
        assert_eq!(state.source, PlaybackSource::None);
        assert!(!state.playing);
        assert!(state.items.is_empty());
    }

    #[test]
    fn delete_keeps_url_playback() {
        let mut state = loaded(3);
        state.play_url("http://x/live.m3u8");
        assert_eq!(state.delete(0), DeleteEffect::None);
        assert_eq!(state.items.len(), 2);
        assert!(matches!(state.source, PlaybackSource::Url(_)));
        assert!(state.playing);
    }

    #[test]
    fn prev_next_respect_bounds() {
        let mut state = loaded(3);
        assert!(!state.can_prev());
        assert!(state.can_next());

        state.play_at(1);
        assert!(state.can_prev());
        assert!(state.can_next());

        state.play_at(2);
        assert!(state.can_prev());
        assert!(!state.can_next());
        state.next(); // 边界，无效果
        assert_eq!(state.source, PlaybackSource::Item(2));

        state.prev();
        assert_eq!(state.source, PlaybackSource::Item(1));

        // URL 播放：两个方向都禁用
        state.play_url("http://x/live.m3u8");
        assert!(!state.can_prev());
        assert!(!state.can_next());
    }

    #[test]
    fn tick_advances_and_stops_at_end() {
        let mut state = loaded(2);
        state.duration = 3.0;
        state.tick();
        state.tick();
        assert_eq!(state.position, 2.0);
        assert!(state.playing);
        state.tick();
        assert_eq!(state.position, 3.0);
        assert!(!state.playing); // 到尾停止
        state.tick(); // 暂停后不再推进
        assert_eq!(state.position, 3.0);
    }

    #[test]
    fn seek_clamps_and_ignores_without_source() {
        let mut state = AppState::new();
        state.seek(50.0);
        assert_eq!(state.position, 0.0); // 无播放源忽略

        state.load_entries(entries(1));
        state.play_at(0); // 导入后不自动播放，需显式选中才有播放源
        state.seek(-10.0);
        assert_eq!(state.position, 0.0);
        state.seek(9999.0);
        assert_eq!(state.position, state.duration);
    }

    #[test]
    fn format_time_matches_original() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(65.0), "1:05");
        assert_eq!(format_time(765.0), "12:45");
        assert_eq!(format_time(-5.0), "0:00");
    }
}

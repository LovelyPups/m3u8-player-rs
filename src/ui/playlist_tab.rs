//! 播放列表 Tab：搜索 + 双行列表项（缩略位 + 名称 + 来源）。
//!
//! 标题与计数已上移到 side_panel 的 Tab 行，这里只负责滚动内容。
//! 参考图的缩略图/时长/分辨率需要额外元数据，当前用来源提示占位，不伪造数据。

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::{ScrollBounce, Scrollbar};
use gpui_kit::component::input::Input;
use gpui_kit::component::v_virtual_list;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;

use super::{ACCENT, BORDER, PLACEHOLDER, RAISED, ROW_HOVER, TEXT, TEXT_MUTED};

/// `M3U8_TRACE_LIST=1`：把播放列表的条目数与可见区/偏移写入 `%TEMP%\m3u8_list.log`。
fn list_trace(count: usize, offset_y: f32, range: (usize, usize)) {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
    if std::env::var_os("M3U8_TRACE_LIST").is_none() {
        return;
    }
    let key = (offset_y * 1000.0) as i64 * 1_000_000 + (range.0 as i64) * 1000 + range.1 as i64;
    if LAST.swap(key, Ordering::Relaxed) == key {
        return;
    }
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join("m3u8_list.log"))
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(f, "count={count} offset_y={offset_y:.0} range={}..{}", range.0, range.1)
        });
}

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let total = view.state.items.len();
    let show_empty = total == 0;

    div()
        .flex()
        .flex_1()
        .min_h(px(0.))
        .flex_col()
        .child(search(view))
        .child(if show_empty {
            empty_hint()
        } else {
            playlist(view, cx)
        })
}

/// 搜索框：与参考图一致，紧贴标题行下方。
fn search(view: &RootView) -> Div {
    div()
        .flex()
        .items_center()
        .px(px(14.))
        .py(px(10.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(Input::new(&view.search_input).w_full())
}

/// 虚拟滚动列表（行高 56，面板 300 - 两侧 padding）。
///
/// ⚠️ `item_sizes` 长度必须等于列表条目数（`items_count = item_sizes.len()`）。
/// ⚠️ 裸 `VirtualList` 不会把滚轮增量转为偏移，必须经 `ScrollBounce` 包裹。
fn playlist(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let count = view.state.filtered_count();
    let sizes = Rc::new(vec![
        gpui::Size {
            width: px(276.),
            height: px(56.),
        };
        count
    ]);
    let last_range = Rc::new(Cell::new((0usize, 0usize)));

    let list = v_virtual_list(
        cx.entity(),
        "playlist",
        sizes,
        {
            let last_range = last_range.clone();
            move |this, range, _, cx| {
                last_range.set((range.start, range.end));
                list_trace(
                    this.state.filtered_count(),
                    this.playlist_scroll.offset().y.as_f32(),
                    (range.start, range.end),
                );
                let filtered = this.state.filtered_indices();
                filtered
                    .iter()
                    .enumerate()
                    .take(range.end)
                    .skip(range.start)
                    .map(|(position, &original)| row(this, cx, original, position + 1))
                    .collect()
            }
        },
    )
    .track_scroll(&view.playlist_scroll);

    list_trace(
        count,
        view.playlist_scroll.offset().y.as_f32(),
        last_range.get(),
    );

    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .relative()
        .overflow_hidden()
        .child(ScrollBounce::new(
            "playlist-scroll",
            &view.playlist_scroll,
            list,
        ))
        .child(
            Scrollbar::vertical(&view.playlist_scroll)
                .viewport_from_layout(),
        )
}

fn empty_hint() -> Div {
    div()
        .flex()
        .flex_1()
        .min_h(px(0.))
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .px(px(20.))
        .child(
            div()
                .text_size(px(16.))
                .text_color(rgb(PLACEHOLDER))
                .child("暂无视频"),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(PLACEHOLDER))
                .child("点击「添加文件」加载 txt 视频列表"),
        )
}

/// 双行列表项：缩略占位 + 名称 + 来源提示。
/// 选中态用整行填充表达（不用左边框条），保持圆角轮廓完整。
fn row(
    view: &RootView,
    cx: &mut Context<RootView>,
    original: usize,
    display_no: usize,
) -> Stateful<Div> {
    let is_active = view.state.source.item_index() == Some(original);
    let entry = &view.state.items[original];
    let hint = source_hint(&entry.url);

    div()
        .id(format!("row-{original}"))
        .relative()
        .w_full()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(56.))
        .px(px(14.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .cursor_pointer()
        .when(is_active, |this| this.bg(rgb(ACCENT)))
        .when(!is_active, |this| this.hover(|s| s.bg(rgb(ROW_HOVER))))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.state.play_at(original);
            this.sync_player(cx);
        }))
        .child(thumb(is_active))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(TEXT))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(format!("{}. {}", display_no, entry.name)),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(if active_hint_color(is_active) { TEXT } else { TEXT_MUTED }))
                        .text_ellipsis()
                        .child(hint),
                ),
        )
}

/// 缩略图占位：44×28 圆角块 + 居中播放标记。
/// 真实缩略图需要引擎抓取首帧，本期只保留稳定的视觉槽位。
fn thumb(active: bool) -> Div {
    div()
        .flex_none()
        .w(px(44.))
        .h(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(rgb(if active { super::ACCENT_SOFT } else { RAISED }))
        .text_size(px(11.))
        .text_color(rgb(if active { TEXT } else { TEXT_MUTED }))
        .child("▶")
}

/// 当前数据里可靠可知的来源提示：HLS + host；不编造时长/分辨率/文件大小。
fn source_hint(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split('/').next().unwrap_or(rest);
    if host.is_empty() {
        "HLS".to_string()
    } else {
        format!("HLS · {host}")
    }
}

/// 选中行副标题在蓝色填充上保持对比。
fn active_hint_color(active: bool) -> u32 {
    if active { TEXT } else { TEXT_MUTED }
}

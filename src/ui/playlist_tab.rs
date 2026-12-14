//! 播放列表 Tab：标题行 + 搜索 + 虚拟滚动列表（原版 .playlist-header / .playlist）。

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::{ScrollBounce, Scrollbar};
use gpui_kit::component::input::Input;
use gpui_kit::component::v_virtual_list;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;

use super::{ACCENT, BORDER, PLACEHOLDER, ROW_HOVER};

/// `M3U8_TRACE_LIST=1`：把播放列表的条目数与可见区/偏移写入 `%TEMP%\m3u8_list.log`
/// （开发/回归诊断，验证虚拟列表滚动：offset 变化 → 可见区刷新）。
fn list_trace(count: usize, offset_y: f32, range: (usize, usize)) {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
    if std::env::var_os("M3U8_TRACE_LIST").is_none() {
        return;
    }
    // 编码 offset_y*1000 与 range 成单个 i64 去重；变化才写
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
        .child(header(cx, total))
        .child(search(view))
        .child(if show_empty {
            empty_hint()
        } else {
            playlist(view, cx)
        })
}

/// 标题行：「播放列表 (N)」+ 添加文件（原版 playlist-header）。
fn header(cx: &mut Context<RootView>, total: usize) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .p(px(15.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::MEDIUM)
                .child(format!("播放列表 ({total})")),
        )
        .child(
            div()
                .id("add-file")
                .flex()
                .items_center()
                .justify_center()
                .px(px(12.))
                .py(px(6.))
                .rounded(px(4.))
                .bg(rgb(0x444444))
                .text_color(rgb(0xffffff))
                .text_size(px(12.))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x555555)))
                .on_click(cx.listener(|this, _, _, cx| this.open_playlist(cx)))
                .child("+ 添加文件"),
        )
}

/// 搜索框（原版 .search-input：bg #1a1a1a、border #444、focus 主题色）。
fn search(view: &RootView) -> Div {
    div()
        .flex()
        .items_center()
        .px(px(15.))
        .py(px(10.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(Input::new(&view.search_input).w_full())
}

/// 虚拟滚动列表（行高 40，行宽按面板 320 - 边框测量）。
///
/// ⚠️ `item_sizes` 长度必须等于列表条目数——`gpui_base::VirtualList` 的
/// `items_count = item_sizes.len()`（virtual_list.rs），若只传 1 个 size，
/// 整个列表只渲染 1 行（表头计数不受影响，出现「N 条却只见第 1 条」）。
///
/// ⚠️ 滚动：裸 `VirtualList` 的 `paint_scroll_claim` 只**声明占有 + 停止冒泡**
/// （`claim_scroll`/`stop_propagation`），**不把滚轮增量转为偏移**——必须用
/// `ScrollBounce` 包裹（gpui-component `List` 的做法），否则滚不动。
/// 外部句柄经 `.track_scroll(&handle)` 共享给 `ScrollBounce` 与 `Scrollbar`。
fn playlist(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let count = view.state.filtered_count();
    let sizes = Rc::new(vec![
        gpui::Size {
            width: px(290.),
            height: px(40.),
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
                // 在闭包内记录（range 新鲜），并带上当前 offset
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

/// 空列表提示（原版 .empty-playlist：占位色大字 + 灰色小字）。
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
                .text_size(px(18.))
                .text_color(rgb(PLACEHOLDER))
                .child("暂无视频"),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(rgb(PLACEHOLDER))
                .child("点击「打开文件」加载 txt 视频列表"),
        )
}

/// 单行：编号 + 名称（原版 .playlist-item：固定 40px、`white-space:nowrap` +
/// `text-overflow:ellipsis` 单行截断、无删除按钮）。
/// 行号按**过滤后**列表编号（原版 `{filteredIndex + 1}.`），点击映射回原始索引。
fn row(
    view: &RootView,
    cx: &mut Context<RootView>,
    original: usize,
    display_no: usize,
) -> Stateful<Div> {
    let is_active = view.state.source.item_index() == Some(original);

    div()
        .id(format!("row-{original}"))
        .relative()
        .w_full() // 原版 .playlist-item{width:100%}：短文件名后空白区也是行的一部分，整行可点
        .flex()
        .items_center()
        .h(px(40.))
        .px(px(15.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .cursor_pointer()
        .when(is_active, |this| this.bg(rgb(ACCENT)))
        .when(!is_active, |this| this.hover(|s| s.bg(rgb(ROW_HOVER))))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.state.play_at(original);
            this.sync_player(cx);
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .text_color(rgb(0xffffff))
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(format!(
                    "{}. {}",
                    display_no,
                    view.state.items[original].name
                )),
        )
}

//! 右侧媒体面板：Tab + 内容 + 底部动作行（参考图右侧栏）。
//!
//! 面板宽度固定 300px：足够显示条目元信息，又明显从属于画面。
//! Tab 与条目计数共用标题行，避免再占一条独立的标题高度。

use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::*;

use crate::app::RootView;

use super::{BORDER, RAISED, RAISED_HOVER, TEXT_MUTED};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let selected = view.state.tab;
    let count = if selected == 0 {
        view.state.items.len()
    } else {
        view.download_tasks.len()
    };

    div()
        .flex()
        .flex_col()
        .w(px(300.))
        .flex_none()
        .bg(rgb(super::PANEL))
        .border_l_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(44.))
                .px(px(14.))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(
                    TabBar::new("side-tabs")
                        .underline()
                        .w(px(190.))
                        .selected_index(selected)
                        .on_click(cx.listener(|this, index: &usize, _, cx| {
                            this.state.tab = *index;
                            cx.notify();
                        }))
                        .child(
                            Tab::new()
                                .label("播放列表")
                                .flex_1()
                                .text_size(px(12.)),
                        )
                        .child(
                            Tab::new()
                                .label("下载")
                                .flex_1()
                                .text_size(px(12.)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(TEXT_MUTED))
                        .child(format!("{count}")),
                )
                .child(
                    super::round_button("side-collapse", "‹").on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_collapsed = true;
                        cx.notify();
                    })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_h(px(0.))
                .flex_col()
                .child(if selected == 0 {
                    super::playlist_tab::render(view, cx)
                } else {
                    super::downloads_tab::render(view, cx)
                }),
        )
        .child(footer(view, cx))
}

/// 底部动作：添加文件 + 排序（对当前过滤结果做升/降序切换）。
fn footer(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let sort_label = if view.state.reversed { "⇅ 原始顺序" } else { "⇅ 排序" };

    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .p(px(12.))
        .border_t_1()
        .border_color(rgb(BORDER))
        .child(
            super::button("side-add", "+ 添加文件", RAISED, RAISED_HOVER)
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| this.open_playlist(cx))),
        )
        .child(
            super::button("side-sort", sort_label, RAISED, RAISED_HOVER).on_click(
                cx.listener(|this, _, _, cx| {
                    this.state.reversed = !this.state.reversed;
                    cx.notify();
                }),
            ),
        )
}

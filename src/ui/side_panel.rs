//! 右侧面板：Tab（播放列表 / 下载）+ 内容（原版 .side-panel，宽 320）。

use gpui_kit::component::tab::{Tab, TabBar};

use gpui_kit::*;

use crate::app::RootView;

use super::{BORDER, PANEL};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let selected = view.state.tab;

    div()
        .flex()
        .flex_col()
        .w(px(320.))
        .flex_none()
        .bg(rgb(PANEL))
        .border_l_1()
        .border_color(rgb(BORDER))
        .child(
            TabBar::new("side-tabs")
                .underline()
                .w_full()
                .selected_index(selected)
                .on_click(cx.listener(|this, index: &usize, _, cx| {
                    this.state.tab = *index;
                    cx.notify();
                }))
                .child(
                    Tab::new()
                        .label("📋 播放列表")
                        .flex_1()
                        .text_size(px(14.)),
                )
                .child(
                    Tab::new()
                        .label("⬇ 下载")
                        .flex_1()
                        .text_size(px(14.)),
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
}

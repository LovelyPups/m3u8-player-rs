//! 顶部头部：标题 + URL 输入 + 播放 + 打开文件（原版 .header）。

use gpui_kit::component::input::Input;
use gpui_kit::*;

use crate::app::RootView;

use super::{ACCENT, ACCENT_HOVER, PANEL};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(20.))
        .py(px(10.))
        .bg(rgb(PANEL))
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::BOLD)
                .child("🎬 M3U8 播放器"),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap(px(10.))
                .child(Input::new(&view.url_input).flex_1())
                .child(
                    super::button("play-url", "播放", ACCENT, ACCENT_HOVER)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.handle_url_play(window, cx)
                        })),
                ),
        )
        .child(
            super::button("open-file", "📁 打开文件", ACCENT, ACCENT_HOVER)
                .on_click(cx.listener(|this, _, _, cx| this.open_playlist(cx))),
        )
}

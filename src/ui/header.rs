//! SourceBar：URL 输入 + 播放 + 打开播放列表。
//!
//! 从常驻顶栏改为按需展开的窄条（标题栏右侧 ⊕ 触发），
//! 让默认窗口呈现参考图的「标题条 + 沉浸画面」结构。
//! 功能入口不丢失：Ctrl+O 仍可直接打开文件对话框。

use gpui_kit::component::input::Input;
use gpui_kit::*;

use crate::app::RootView;

use super::{ACCENT, ACCENT_HOVER, BORDER, PANEL, RAISED, RAISED_HOVER, TEXT_MUTED};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(52.))
        .flex_none()
        .px(px(16.))
        .bg(rgb(PANEL))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(TEXT_MUTED))
                .child("打开媒体"),
        )
        .child(Input::new(&view.url_input).flex_1())
        .child(
            super::button("play-url", "播放", ACCENT, ACCENT_HOVER).on_click(cx.listener(
                |this, _, window, cx| this.handle_url_play(window, cx),
            )),
        )
        .child(
            super::button("open-file", "打开文件", RAISED, RAISED_HOVER).on_click(cx.listener(
                |this, _, _, cx| this.open_playlist(cx),
            )),
        )
}

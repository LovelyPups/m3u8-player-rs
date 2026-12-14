//! 标题栏：窗口装饰点 + 居中「片名 — 元信息」+ 右侧（侧栏开关 / 全屏）。
//!
//! 参考图把窗口标题当信息条：识别当前对象比放一排操作按钮更重要。
//! URL 输入与打开文件移到按需展开的 SourceBar（header.rs），不再常驻占高。

use gpui_kit::*;

use crate::app::RootView;

use super::{BORDER, PANEL, TEXT, TEXT_MUTED};

/// 标题栏固定 44px；左右各留等宽槽位，让中间标题真正居中。
pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let title = view
        .state
        .current_name()
        .unwrap_or_else(|| "M3U8 播放器".to_string());
    let meta = view.media_meta();
    let sidebar_glyph = if view.sidebar_collapsed { "▤" } else { "☰" };

    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .h(px(44.))
        .flex_none()
        .px(px(16.))
        .bg(rgb(PANEL))
        .border_b_1()
        .border_color(rgb(BORDER))
        // 左槽：窗口装饰点（参考图的视觉锚点；颜色属平台装饰例外）
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w(px(60.))
                .child(traffic_light(0xff5f57))
                .child(traffic_light(0xfebc2e))
                .child(traffic_light(0x28c840)),
        )
        // 中槽：当前对象 + 一行元信息
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(TEXT))
                        .text_ellipsis()
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(TEXT_MUTED))
                        .text_ellipsis()
                        .child(meta),
                ),
        )
        // 右槽：侧栏开关 + 全屏（均保留键盘路径，见 app.rs 绑定）
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w(px(60.))
                .child(
                    super::round_button("title-sidebar", sidebar_glyph).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.sidebar_collapsed = !this.sidebar_collapsed;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    super::round_button("title-fullscreen", "⛶").on_click(cx.listener(
                        |this, _, window, cx| this.toggle_fullscreen(window, cx),
                    )),
                ),
        )
}

fn traffic_light(color: u32) -> Div {
    div()
        .w(px(10.))
        .h(px(10.))
        .rounded(px(5.))
        .bg(rgb(color))
}

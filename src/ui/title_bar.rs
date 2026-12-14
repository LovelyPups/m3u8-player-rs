//! 标题栏：GPUI Kit `TitleBar` 承接平台窗口控件与拖拽；
//! 中间放片名 / 元信息，右侧侧栏与全屏入口。
//!
//! 不再手绘假 traffic lights，避免与系统栏叠成双层，并符合平台装饰约定。

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable, TitleBar};
use gpui_kit::*;

use crate::app::RootView;

/// 使用官方 TitleBar：系统最小化/最大化/关闭（及 macOS traffic lights）由组件绘制。
pub fn render(view: &RootView, cx: &mut Context<RootView>) -> TitleBar {
    let title = view
        .state
        .current_name()
        .unwrap_or_else(|| "M3U8 播放器".to_string());
    let meta = view.media_meta();
    let sidebar_collapsed = view.sidebar_collapsed;
    let sidebar_icon = if sidebar_collapsed {
        IconName::PanelRightOpen
    } else {
        IconName::PanelRightClose
    };
    let sidebar_tooltip = if sidebar_collapsed {
        "显示侧栏"
    } else {
        "隐藏侧栏"
    };
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    TitleBar::new()
        // 左占位：与右侧动作槽等宽，让片名在内容区真正居中
        .child(div().w(px(72.)).flex_none())
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(1.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .text_ellipsis()
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .text_ellipsis()
                        .child(meta),
                ),
        )
        // 交互区必须 occlude，否则 Windows 上会被当成拖拽热区（gpui-kit#2447）
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_1()
                .w(px(72.))
                .flex_none()
                .occlude()
                .child(
                    Button::new("title-sidebar")
                        .ghost()
                        .xsmall()
                        .icon(sidebar_icon)
                        .tooltip(sidebar_tooltip)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_collapsed = !this.sidebar_collapsed;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("title-fullscreen")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Fullscreen)
                        .tooltip("全屏")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_fullscreen(window, cx);
                        })),
                ),
        )
}

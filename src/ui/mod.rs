//! 各区块渲染：自由函数，接收 `&RootView` + `Context<RootView>`（DESIGN §4.2）。

pub mod bottom_bar;
pub mod control_bar;
pub mod downloads_tab;
pub mod header;
pub mod playlist_tab;
pub mod side_panel;
pub mod video_stage;

use gpui_kit::*;

// ---- 与原版一致的配色（src/index.html / src/App.css）----
/// 页面背景
pub const BG: u32 = 0x1a1a1a;
/// 面板/头部/控制条背景
pub const PANEL: u32 = 0x2a2a2a;
/// 主色（原版 #4a90d9）
pub const ACCENT: u32 = 0x4a90d9;
/// 主色悬停
pub const ACCENT_HOVER: u32 = 0x5a9fe9;
/// 分隔线
pub const BORDER: u32 = 0x333333;
/// 列表行悬停
pub const ROW_HOVER: u32 = 0x3a3a3a;
/// 控制条按钮
pub const CONTROL_BTN: u32 = 0x3a3a3a;
/// 控制条按钮悬停
pub const CONTROL_BTN_HOVER: u32 = 0x4a4a4a;
/// 成功
pub const SUCCESS: u32 = 0x4caf50;
/// 失败
pub const ERROR: u32 = 0xf44336;
/// 警告/缓存
pub const WARNING: u32 = 0xf39c12;
/// 占位文案
pub const PLACEHOLDER: u32 = 0x666666;

/// 统一小按钮：底色/悬停色按原版 CSS 定制
/// （gpui Button 的主题 hover 会覆盖自定义底色，故用 div 自绘）。
pub fn button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    bg: u32,
    hover_bg: u32,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(32.))
        .px(px(12.))
        .rounded(px(4.))
        .bg(rgb(bg))
        .text_color(rgb(0xffffff))
        .text_size(px(14.))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(hover_bg)))
        .child(text.into())
}

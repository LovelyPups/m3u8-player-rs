//! 各区块渲染：自由函数，接收 `&RootView` + `Context<RootView>`（DESIGN §4.2）。
//!
//! 视觉基准：`PLAYER_LAYOUT_DESIGN.md`（参考图 player-preview.png）。
//! 配色由一组语义 token 常量集中管理；组件内不散落裸色值。

pub mod bottom_bar;
pub mod control_bar;
pub mod downloads_tab;
pub mod header;
pub mod playlist_tab;
pub mod side_panel;
pub mod title_bar;
pub mod video_stage;

use gpui_kit::*;

// ---- 语义配色（深色主题）----
// 参考图：近黑画布 + 深灰面板 + 克制蓝强调；层级靠背景/发丝线，不靠阴影。

/// 窗口与画面画布
pub const CANVAS: u32 = 0x111114;
/// 页面背景（兼容旧引用）
pub const BG: u32 = CANVAS;
/// 面板/标题栏/侧栏背景
pub const PANEL: u32 = 0x1c1c20;
/// 抬升表面：按钮、徽标、悬浮卡片
pub const RAISED: u32 = 0x2a2a31;
/// 抬升表面悬停
pub const RAISED_HOVER: u32 = 0x3a3a44;
/// 主色（进度、选中态）
pub const ACCENT: u32 = 0x0a84ff;
/// 主色悬停
pub const ACCENT_HOVER: u32 = 0x409cff;
/// 主色弱底（徽标）
pub const ACCENT_SOFT: u32 = 0x16355c;
/// 发丝分隔线
pub const BORDER: u32 = 0x303038;
/// 列表行悬停
pub const ROW_HOVER: u32 = 0x24242b;
/// 控制条按钮
pub const CONTROL_BTN: u32 = RAISED;
/// 控制条按钮悬停
pub const CONTROL_BTN_HOVER: u32 = RAISED_HOVER;
/// 主文本
pub const TEXT: u32 = 0xf2f2f7;
/// 次要文本（元信息、时长）
pub const TEXT_MUTED: u32 = 0x9a9aa5;
/// 弱文本（占位、禁用）
pub const PLACEHOLDER: u32 = 0x6a6a75;
/// 成功
pub const SUCCESS: u32 = 0x30d158;
/// 失败
pub const ERROR: u32 = 0xff453a;
/// 警告/缓存
pub const WARNING: u32 = 0xff9f0a;

/// 统一小按钮：底色/悬停色按语义 token 传入。
///
/// 用 div 自绘而非 gpui Button：主题 hover 会覆盖自定义底色，
/// 且这里需要与参考图一致的精确尺寸/圆角。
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
        .rounded(px(6.))
        .bg(rgb(bg))
        .text_color(rgb(TEXT))
        .text_size(px(13.))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover_bg)))
        .child(text.into())
}

/// 圆形悬浮按钮：画面叠加层与标题栏上的图标入口。
/// 固定 28px 圆形命中区，图标居中，避免不同字形导致视觉漂移。
pub fn round_button(id: impl Into<ElementId>, glyph: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(28.))
        .h(px(28.))
        .rounded(px(14.))
        .bg(rgb(RAISED))
        .text_color(rgb(TEXT))
        .text_size(px(12.))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(RAISED_HOVER)))
        .child(glyph.into())
}

/// 胶囊徽标：画面左上角的流类型/源类型标记。
/// 高度固定 20px，圆角 5px（小于短边一半，保持矩形感）。
pub fn badge(text: impl Into<SharedString>, bg: u32, fg: u32) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(20.))
        .px(px(7.))
        .rounded(px(5.))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

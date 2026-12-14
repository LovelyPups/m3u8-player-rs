//! 浮动 toast：替代原常驻底栏，只在有消息时出现于画面右下、控制条上方。
//!
//! 原底栏的下载/缓存按钮已迁入控制条右侧操作组；
//! 这里只保留异步状态反馈，避免为一条消息常占一行窗口高度。

use gpui_kit::component::Sizable;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;
use crate::state::ToastKind;

use super::{ERROR, RAISED, SUCCESS, WARNING};

pub fn toast_overlay(view: &RootView) -> Div {
    let Some(toast) = &view.state.toast else {
        return div();
    };

    let color = match toast.kind {
        ToastKind::Success | ToastKind::Progress => SUCCESS,
        ToastKind::Error => ERROR,
        ToastKind::Info => WARNING,
    };
    let is_progress = toast.kind == ToastKind::Progress;

    let row = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .rounded(px(6.))
        .bg(rgb(RAISED));

    let row = if is_progress {
        row.child(
            ProgressCircle::new("bottom-toast-spinner")
                .loading(true)
                .with_size(gpui_kit::component::Size::Small)
                .color(rgb(color)),
        )
    } else {
        row
    };

    div()
        .absolute()
        .right(px(18.))
        .bottom(px(72.))
        .child(row.child(
            div()
                .min_w(px(0.))
                .text_size(px(11.))
                .text_color(rgb(color))
                .child(toast.message.clone()),
        ))
}

//! 底部栏：文件名 + 下载/缓存按钮 + toast（原版 .bottom-bar / .download-bar）。
//!
//! M3：下载按钮加入队列后禁用，直到该任务完成/失败；缓存按钮保持原版阻塞式交互
//! （禁用 + "缓存中..."，完成/失败后恢复并显示路径/原因）。

use gpui_kit::component::Sizable;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;
use crate::state::ToastKind;

use super::{ERROR, SUCCESS, WARNING};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let state = &view.state;
    let name = state.current_name();

    div()
        .flex()
        .items_center()
        .gap(px(15.))
        .px(px(15.))
        .py(px(8.))
        .bg(rgb(0x333333))
        .border_t_1()
        .border_color(rgb(0x444444))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .text_color(rgb(0xaaaaaa))
                .text_ellipsis()
                .child(name.clone().unwrap_or_default()),
        )
        .child(download_button(view, cx, name.is_some()))
        .child(cache_button(view, cx, name.is_some()))
        .child(toast(view))
}

/// ⬇下载（原版 #28a745 hover #34c759；无播放源或已有任务在跟随时禁用）。
fn download_button(view: &RootView, cx: &mut Context<RootView>, has_source: bool) -> Stateful<Div> {
    let enabled = has_source && view.download_watch.is_none();
    let button = div()
        .id("download-btn")
        .flex()
        .items_center()
        .px(px(14.))
        .py(px(6.))
        .rounded(px(4.))
        .bg(rgb(if enabled { 0x28a745 } else { 0x555555 }))
        .text_color(rgb(0xffffff))
        .text_size(px(13.))
        .cursor_pointer()
        .when(enabled, |this| this.hover(|style| style.bg(rgb(0x34c759))))
        .child("⬇ 下载");

    if enabled {
        button.on_click(cx.listener(|this, _, _, cx| this.start_download(cx)))
    } else {
        button
    }
}

/// 💾缓存视频（原版 #f39c12 hover #e67e22；缓存中禁用并显示「缓存中...」）。
fn cache_button(view: &RootView, cx: &mut Context<RootView>, has_source: bool) -> Stateful<Div> {
    let busy = view.cache_busy;
    let enabled = has_source && !busy;
    let button = div()
        .id("cache-btn")
        .flex()
        .items_center()
        .px(px(14.))
        .py(px(6.))
        .rounded(px(4.))
        .bg(rgb(if enabled { WARNING } else { 0x555555 }))
        .text_color(rgb(0xffffff))
        .text_size(px(13.))
        .when(enabled, |this| this.cursor_pointer())
        .when(enabled, |this| this.hover(|style| style.bg(rgb(0xe67e22))))
        .child(if busy { "缓存中..." } else { "💾 缓存视频" });

    if enabled {
        button.on_click(cx.listener(|this, _, _, cx| this.start_cache(cx)))
    } else {
        button
    }
}

/// toast（原版 12px，成功/进行中绿、失败红；Info 为警告色）。
fn toast(view: &RootView) -> Div {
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
        .gap(px(6.))
        .max_w(px(520.))
        .text_size(px(12.))
        .text_color(rgb(color));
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
    row.child(
        div()
            .min_w(px(0.))
            .text_ellipsis()
            .child(toast.message.clone()),
    )
}

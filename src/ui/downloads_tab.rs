//! 下载 Tab（M3，DESIGN §5.5 / §5.6）：任务计数 + 刷新全部/清空 + 任务卡片
//! （进度条、状态文案、按钮矩阵）。

use gpui_kit::component::progress::Progress;
use gpui_kit::*;

use crate::app::RootView;
use crate::download::{DownloadTask, TaskStatus};

use super::{ACCENT, BORDER, ERROR, SUCCESS, WARNING};

/// 原版「进行中」状态色（#ff9800）。
const DOING: u32 = 0xff9800;

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let tasks = &view.download_tasks;

    div()
        .flex()
        .flex_1()
        .min_h(px(0.))
        .flex_col()
        .child(actions(view, cx))
        .child(if tasks.is_empty() {
            empty().into_any_element()
        } else {
            list(view, cx).into_any_element()
        })
}

/// 操作行（原版 .dl-actions：N 个任务 + 刷新全部 + 清空）。
fn actions(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let count = view.download_tasks.len();

    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .p(px(15.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .flex_1()
                .text_size(px(13.))
                .text_color(rgb(0x888888))
                .child(format!("{count} 个任务")),
        )
        .child(
            small_action("dl-refresh-all", "刷新全部", WARNING, 0xe67e22)
                .on_click(cx.listener(|this, _, _, cx| this.refresh_all_downloads(cx))),
        )
        .child(
            small_action("dl-clear", "清空", 0x444444, 0x555555)
                .on_click(cx.listener(|this, _, _, cx| this.clear_downloads(cx))),
        )
}

fn small_action(id: &'static str, text: &'static str, bg: u32, hover: u32) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(3.))
        .bg(rgb(bg))
        .text_color(rgb(0xffffff))
        .text_size(px(12.))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)))
        .child(text)
}

fn empty() -> Div {
    div().flex().flex_1().items_center().justify_center().child(
        div()
            .p(px(30.))
            .text_size(px(13.))
            .text_color(rgb(0x555555))
            .child("暂无下载任务"),
    )
}

fn list(view: &RootView, cx: &mut Context<RootView>) -> Stateful<Div> {
    div()
        .id("dl-items")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .children(
            view.download_tasks
                .iter()
                .enumerate()
                .map(|(index, task)| task_card(task, index, cx)),
        )
}

fn task_card(
    task: &DownloadTask,
    index: usize,
    cx: &mut Context<RootView>,
) -> Stateful<Div> {
    let percent = if task.total > 0 {
        (task.current as f32 / task.total as f32 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let status = task.status;
    let (icon, text, color) = match status {
        TaskStatus::Complete => ("✓", "完成".to_string(), SUCCESS),
        TaskStatus::Error => ("✗", "失败".to_string(), ERROR),
        TaskStatus::Paused => ("⟳", "已暂停".to_string(), DOING),
        _ => (
            "⟳",
            if task.total > 0 {
                format!("{}/{}", task.current, task.total)
            } else {
                "等待中".to_string()
            },
            DOING,
        ),
    };

    div()
        .id(("dl-item", index))
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(12.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .text_size(px(13.))
                .text_color(rgb(0xdddddd))
                .text_ellipsis()
                .child(task.name.clone()),
        )
        .child(
            Progress::new(("dl-bar", task.id))
                .value(percent)
                .color(rgb(SUCCESS)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(color))
                        .child(format!("【{icon}】{text}")),
                )
                .child(actions_for(task, cx)),
        )
}

/// 按钮矩阵（原版：失败→重试；暂停→继续；进行中→暂停+刷新）。
fn actions_for(task: &DownloadTask, cx: &mut Context<RootView>) -> Div {
    let row = div().flex().items_center().gap(px(6.));
    let id = task.id;

    match task.status {
        TaskStatus::Error => row.child(
            mini_button(format!("dl-retry-{id}"), "重试", ERROR, 0xd32f2f).on_click(
                cx.listener(move |this, _, _, cx| this.retry_download(id, cx)),
            ),
        ),
        TaskStatus::Paused => row.child(
            mini_button(format!("dl-resume-{id}"), "继续", SUCCESS, 0x388e3c).on_click(
                cx.listener(move |this, _, _, cx| this.retry_download(id, cx)),
            ),
        ),
        TaskStatus::Downloading | TaskStatus::Pausing => row
            .child(
                mini_button(format!("dl-pause-{id}"), "暂停", 0x2196f3, 0x1976d2).on_click(
                    cx.listener(move |this, _, _, cx| this.pause_download(id, cx)),
                ),
            )
            .child(
                mini_button(format!("dl-refresh-{id}"), "刷新", WARNING, 0xe67e22).on_click(
                    cx.listener(move |this, _, _, cx| this.retry_download(id, cx)),
                ),
            ),
        TaskStatus::Merging => row.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(ACCENT))
                .child("合并中"),
        ),
        _ => row,
    }
}

fn mini_button(
    id: impl Into<ElementId>,
    text: impl Into<String>,
    bg: u32,
    hover: u32,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(3.))
        .bg(rgb(bg))
        .text_color(rgb(0xffffff))
        .text_size(px(11.))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)))
        .child(text.into())
}

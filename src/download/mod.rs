//! 下载子系统（M3，DESIGN §5.5）：任务状态机、并发分片下载、断点续传、暂停、
//! 重试、AES-128 解密、合并落盘、历史持久化。
//!
//! 线程模型：每个任务在自己的 `std::thread` 里跑流水线（阻塞 HTTP + 文件 IO），
//! 通过 `async_channel` 把状态/进度事件送回 GPUI 主线程；UI 只读事件。

mod history;
mod http;
mod m3u8;
mod pipeline;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use http::HttpClient;
pub use m3u8::{parse as parse_m3u8, ByteRange, MediaPlaylist, Playlist, Segment};

/// 任务状态（与原版 history.status 字符串一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Queued,
    Parsing,
    Downloading,
    Pausing,
    Paused,
    Merging,
    Complete,
    Error,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Parsing => "parsing",
            TaskStatus::Downloading => "downloading",
            TaskStatus::Pausing => "pausing",
            TaskStatus::Paused => "paused",
            TaskStatus::Merging => "merging",
            TaskStatus::Complete => "complete",
            TaskStatus::Error => "error",
        }
    }

    /// 宽松解析：兼容原版遗留的 `pending` / UI 内的 `done` / `fail`。
    pub fn from_str_lenient(value: &str) -> Self {
        match value {
            "parsing" => TaskStatus::Parsing,
            "downloading" => TaskStatus::Downloading,
            "pausing" => TaskStatus::Pausing,
            "paused" => TaskStatus::Paused,
            "merging" => TaskStatus::Merging,
            "complete" | "done" => TaskStatus::Complete,
            "error" | "fail" | "failed" => TaskStatus::Error,
            _ => TaskStatus::Queued,
        }
    }

    /// 是否处于"进行中"（任务卡片显示 暂停/刷新 按钮）。
    pub fn is_active(self) -> bool {
        matches!(
            self,
            TaskStatus::Queued
                | TaskStatus::Parsing
                | TaskStatus::Downloading
                | TaskStatus::Pausing
                | TaskStatus::Merging
        )
    }
}

impl Serialize for TaskStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for TaskStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(TaskStatus::from_str_lenient(&raw))
    }
}

/// 下载历史条目（字段与原版 `downloads.json` 完全一致）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTask {
    pub id: u32,
    pub name: String,
    pub url: String,
    /// 毫秒时间戳（`Date.now()`）。
    pub timestamp: u64,
    pub status: TaskStatus,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub current: usize,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub error_message: String,
}

/// 单条进度/状态更新（对应原版 `download-progress` 事件负载）。
#[derive(Debug, Clone)]
pub struct TaskUpdate {
    pub id: u32,
    pub status: TaskStatus,
    pub message: String,
    pub current: Option<usize>,
    pub total: Option<usize>,
    pub file_path: Option<String>,
    /// 缓存任务的进度：不进下载列表，只用于底部 toast。
    pub ephemeral: bool,
}

#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Update(TaskUpdate),
    CacheFinished {
        success: bool,
        message: String,
        path: Option<String>,
    },
}

/// 下载管理器：UI 侧持有，任务线程共享同一份 [`Inner`]。
#[derive(Clone)]
pub struct DownloadManager {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    client: Result<HttpClient, String>,
    history: Mutex<Vec<DownloadTask>>,
    running: Mutex<HashSet<u32>>,
    pause_flags: Mutex<HashMap<u32, Arc<AtomicBool>>>,
    events: async_channel::Sender<DownloadEvent>,
    next_id: AtomicU32,
}

impl DownloadManager {
    /// 创建管理器并返回事件接收端（GPUI 侧用 `cx.spawn` 持续消费）。
    pub fn new() -> (Self, async_channel::Receiver<DownloadEvent>) {
        let (tx, rx) = async_channel::unbounded();
        let tasks = history::load_history();
        // 原版计数器每次启动从 0 开始，会和历史任务 ID 冲突；这里从历史最大 ID 续号。
        let next_id = tasks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let inner = Inner {
            client: HttpClient::new(),
            history: Mutex::new(tasks),
            running: Mutex::new(HashSet::new()),
            pause_flags: Mutex::new(HashMap::new()),
            events: tx,
            next_id: AtomicU32::new(next_id),
        };
        (
            Self {
                inner: Arc::new(inner),
            },
            rx,
        )
    }

    /// 历史快照（最新在前）。
    pub fn history(&self) -> Vec<DownloadTask> {
        self.inner.history.lock().unwrap().clone()
    }

    pub fn is_running(&self, id: u32) -> bool {
        self.inner.running.lock().unwrap().contains(&id)
    }

    /// 加入下载队列，返回任务 ID（原版 `download-video`）。
    pub fn enqueue(&self, name: impl Into<String>, url: impl Into<String>) -> u32 {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let task = DownloadTask {
            id,
            name: name.into(),
            url: url.into(),
            timestamp: timestamp_ms(),
            status: TaskStatus::Queued,
            total: 0,
            current: 0,
            file_path: String::new(),
            error_message: String::new(),
        };
        {
            let mut history = self.inner.history.lock().unwrap();
            history.insert(0, task);
            history::save_history(&history);
        }
        self.inner.emit_update(
            id,
            TaskStatus::Queued,
            "准备中...",
            None,
            None,
            None,
            false,
        );
        spawn_download(self.inner.clone(), id);
        id
    }

    /// 暂停：置暂停标记，实际在批次边界生效（原版 `pause-download`）。
    pub fn pause(&self, id: u32) {
        let flag = self.inner.pause_flag(id);
        flag.store(true, Ordering::SeqCst);
        if self.is_running(id) {
            self.inner
                .emit_update(id, TaskStatus::Pausing, "暂停中...", None, None, None, false);
        } else if let Some(task) = self.inner.task(id)
            && task.status.is_active()
        {
            self.inner
                .emit_update(id, TaskStatus::Paused, "已暂停", None, None, None, false);
        }
    }

    /// 重试 / 继续 / 刷新（原版都用 `retry-download`）：重跑流水线，天然断点续传。
    pub fn retry(&self, id: u32) {
        if self.is_running(id) {
            return; // 进行中的任务不重复启动（避免并发写同一批分片）
        }
        let Some(task) = self.inner.task(id) else {
            return;
        };
        if task.status == TaskStatus::Complete {
            return;
        }
        self.inner.pause_flag(id).store(false, Ordering::SeqCst);
        self.inner.emit_update(
            id,
            TaskStatus::Queued,
            "继续下载中...",
            None,
            None,
            None,
            false,
        );
        spawn_download(self.inner.clone(), id);
    }

    /// 缓存当前视频（阻塞式交互由 UI 表达：禁用按钮 + "缓存中..."）。
    pub fn cache(&self, name: impl Into<String>, url: impl Into<String>) {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let name = name.into();
        let url = url.into();
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            let outcome = pipeline::run_cache(&inner, id, &name, &url);
            inner.send_event(DownloadEvent::CacheFinished {
                success: outcome.success,
                message: outcome.message,
                path: outcome.path,
            });
        });
    }

    /// 清空历史（不取消进行中任务，与原版一致；已下载文件保留）。
    pub fn clear(&self) {
        let mut history = self.inner.history.lock().unwrap();
        history.clear();
        history::save_history(&history);
    }
}

impl Inner {
    pub(crate) fn client(&self) -> Result<&HttpClient, String> {
        self.client.as_ref().map_err(|error| error.clone())
    }

    pub(crate) fn task(&self, id: u32) -> Option<DownloadTask> {
        let history = self.history.lock().unwrap();
        history.iter().find(|task| task.id == id).cloned()
    }

    pub(crate) fn send_event(&self, event: DownloadEvent) {
        let _ = self.events.try_send(event);
    }

    /// 取（或创建）任务的暂停标记。同一任务的所有线程共享同一个 `AtomicBool`。
    pub(crate) fn pause_flag(&self, id: u32) -> Arc<AtomicBool> {
        let mut flags = self.pause_flags.lock().unwrap();
        flags
            .entry(id)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone()
    }

    /// 更新任务状态与进度并落盘，同时向 UI 发事件。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_update(
        &self,
        id: u32,
        status: TaskStatus,
        message: impl Into<String>,
        current: Option<usize>,
        total: Option<usize>,
        file_path: Option<String>,
        ephemeral: bool,
    ) {
        let message = message.into();
        let mut saved = None;
        if !ephemeral {
            let mut history = self.history.lock().unwrap();
            if let Some(task) = history.iter_mut().find(|task| task.id == id) {
                task.status = status;
                if let Some(current) = current {
                    task.current = current;
                }
                if let Some(total) = total {
                    task.total = total;
                }
                if let Some(path) = &file_path {
                    task.file_path = path.clone();
                }
                if status == TaskStatus::Error {
                    task.error_message = message.clone();
                } else if status == TaskStatus::Complete {
                    task.error_message.clear();
                }
            }
            history::save_history(&history);
            saved = Some(history.clone());
        }
        drop(saved);
        self.send_event(DownloadEvent::Update(TaskUpdate {
            id,
            status,
            message,
            current,
            total,
            file_path,
            ephemeral,
        }));
    }
}

fn spawn_download(inner: Arc<Inner>, id: u32) {
    if !inner.running.lock().unwrap().insert(id) {
        return;
    }
    std::thread::spawn(move || {
        pipeline::run_download(&inner, id);
        inner.running.lock().unwrap().remove(&id);
        // 任务结束时清掉暂停标记，避免下次重试立即又被暂停。
        inner.pause_flags.lock().unwrap().remove(&id);
    });
}

fn timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_strings_match_original_history() {
        assert_eq!(TaskStatus::Queued.as_str(), "queued");
        assert_eq!(TaskStatus::Complete.as_str(), "complete");
        assert_eq!(TaskStatus::from_str_lenient("pending"), TaskStatus::Queued);
        assert_eq!(TaskStatus::from_str_lenient("done"), TaskStatus::Complete);
        assert_eq!(TaskStatus::from_str_lenient("fail"), TaskStatus::Error);
        assert_eq!(
            TaskStatus::from_str_lenient("nonsense"),
            TaskStatus::Queued
        );
    }

    #[test]
    fn history_json_roundtrip_uses_camel_case_fields() {
        let task = DownloadTask {
            id: 3,
            name: "示例".into(),
            url: "https://example.com/a.m3u8".into(),
            timestamp: 1_700_000_000_000,
            status: TaskStatus::Downloading,
            total: 10,
            current: 4,
            file_path: "C:/x.ts".into(),
            error_message: String::new(),
        };
        let json = serde_json::to_string(&task).unwrap();
        assert!(json.contains("\"filePath\":\"C:/x.ts\""), "{json}");
        assert!(json.contains("\"errorMessage\":\"\""), "{json}");
        let parsed: DownloadTask = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, 3);
        assert_eq!(parsed.status, TaskStatus::Downloading);
        assert_eq!(parsed.current, 4);
    }

    #[test]
    fn lenient_history_parsing_accepts_original_files() {
        let raw = r#"[{"id":1,"name":"a","url":"https://e/a.m3u8","timestamp":1,"status":"pending","total":0,"current":0,"filePath":"","errorMessage":""}]"#;
        let tasks: Vec<DownloadTask> = serde_json::from_str(raw).unwrap();
        assert_eq!(tasks[0].status, TaskStatus::Queued);
    }
}

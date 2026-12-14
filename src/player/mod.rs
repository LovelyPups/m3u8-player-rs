//! 播放引擎模块（DESIGN §3.2 / §5.4）。
//!
//! `PlayerEngine` 对外提供 open/play/pause/seek/set_volume/stop 与事件流；
//! UI 层通过 `async_channel::Receiver<PlayerEvent>` 收事件并 `cx.notify()`。

mod audio;
mod clock;
mod engine;
mod frame;
mod hw;
mod prefetch;

pub use engine::{PlayerEngine, PlayerEvent};
pub use prefetch::TimeRange;

//! 播放引擎：FFmpeg demux/decode + swscale/swresample + cpal 输出（DESIGN §3.2/§5.4）。
//!
//! 线程划分（会话）：
//! - `demux_thread`：打开源、读包、**视频就地解码**、音频包路由；处理 seek/EOS。
//! - `audio_decode_thread`：解码 + swresample → 无锁 SPSC 环（主时钟来源）。
//! - `present_thread`：从单槽 `pending` 取帧，按主时钟写入 `latest` 并上报 FrameReady。
//! - `ticker_thread`：每 250ms 上报 Position。
//! - `audio-output`（audio.rs）：cpal 回调推进主时钟。

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::thread;
use std::time::Duration;

use async_channel::Sender;
use ffmpeg_next as ffmpeg;
use ffmpeg::ChannelLayout;
use ffmpeg::codec::Parameters;
use ffmpeg::format::{Pixel, Sample};
use ffmpeg::format::sample::Type as SampleType;
use ffmpeg::media::Type;
use ffmpeg::software::resampling::context::Context as Resampler;
use ffmpeg::software::scaling::context::Context as Scaler;
use ffmpeg::software::scaling::flag::Flags;
use ffmpeg::util::frame::audio::Audio as AudioFrame;
use ffmpeg::util::frame::video::Video as VideoRaw;

use super::audio::{self, AudioLevel, AudioProducer};
use super::clock::Clock;
use super::frame::{self, FramePool, VideoFrame};
use super::hw;
use super::prefetch::{PrefetchSession, TimeRange};

/// 引擎 → UI 的事件（经 async_channel → 主线程 notify）。
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// 源打开成功：点播 `duration = Some(secs)`；直播 `None`。
    Opened {
        duration: Option<f64>,
        has_video: bool,
    },
    /// 播放位置（每 250ms）。
    Position(f64),
    /// 播放结束（EOS）。
    Ended,
    /// 新帧已就绪（UI 调用 `take_frame` 取走）。
    FrameReady,
    /// 打开/解码失败。
    Error(String),
}

/// 引擎共享状态（会话内）。
pub struct Shared {
    pub clock: Clock,
    pub latest: Mutex<Option<VideoFrame>>,
    pub paused: AtomicBool,
    pub seeking: AtomicBool,
    pub seek: Mutex<Option<f64>>,
    pub seek_gen: AtomicU64,
    pub volume: AtomicU32,
    pub stop: AtomicBool,
    /// 预缓冲中：此时时钟不启动、声卡只输出静音且不消耗环形缓冲，
    /// 等音频攒够 0.5s 再「开播」，保证开头音画同步、不出现瞬间静音。
    pub prebuffering: AtomicBool,
    /// 流起始时间（AV_TIME_BASE 微秒），seek 需要加上它才是绝对时间线。
    pub stream_start_us: AtomicI64,
    /// 是否含视频流（预缓冲开播条件之一）。
    pub has_video: AtomicBool,
    /// 流已初始化（解码线程已拿到参数）。预缓冲必须等它，否则会把「尚未
    /// 探明是否有视频」当成「没有视频」而提前开播。
    pub stream_ready: AtomicBool,
    pub events: Sender<PlayerEvent>,
    /// 已解码音频样本数（诊断：音频是否在产出）。
    pub audio_samples: AtomicU64,
    /// 实际使用的音频采样率（0 = 无声/系统时钟）。
    pub audio_rate: AtomicU32,
    /// 诊断：视频包因 GOP 丢弃等被跳过的数量。
    pub vpkts_dropped: AtomicU64,
    /// 诊断：已解码视频帧数。
    pub vframes_decoded: AtomicU64,
    /// 诊断：已展示视频帧数。
    pub vframes_presented: AtomicU64,
    /// 诊断：展示时 pts 非递增（重复/乱序）的帧数。
    pub vframes_dup_pts: AtomicU64,
    /// 央视 h5e 加密标记计数（见 `is_h5e_packet`）。
    pub h5e_markers: AtomicU64,
    /// 诊断：音频包队列深度。
    pub aq: AtomicU64,
    /// 诊断：累计送入音频解码的包数。
    pub apkts_in: AtomicU64,
    /// 诊断：音频欠载次数（回调没取到足够样本）。
    pub audio_underruns: AtomicU64,
    /// 暂停态 seek 后：下一帧直写 `latest`，刷新静帧。
    pub force_still: AtomicBool,
    /// 暂停 / stop / seek 唤醒 demux、音频背压等待。
    pub wake_lock: Mutex<()>,
    pub wake_cv: Condvar,
    /// BGRA 帧缓冲池。
    pub frame_pool: FramePool,
    /// 单槽待展示帧（demux 覆盖写入；present 取走）。
    pub pending: Mutex<Option<VideoFrame>>,
    /// pending 更新通知 present。
    pub pending_cv: Condvar,
    /// 画面区 backing 像素尺寸（含 DPI）；0 表示未知，缩放时用源分辨率。
    pub display_w: AtomicU32,
    pub display_h: AtomicU32,
    /// ABR：demux 重开目标 URL（代理 media playlist）。
    abr_switch: Mutex<Option<String>>,
    /// ABR/重开后音频解码器参数（音频线程消费）。
    pending_audio_init: Mutex<Option<(usize, ffmpeg::Rational, i64, Parameters)>>,
    /// 最近解码音频帧 PTS（秒，bits）；漂移校正用。
    audio_pts_bits: AtomicU64,
}

impl Shared {
    pub fn new(events: Sender<PlayerEvent>, volume: f32) -> Self {
        Self {
            clock: Clock::new(),
            latest: Mutex::new(None),
            paused: AtomicBool::new(false),
            seeking: AtomicBool::new(false),
            seek: Mutex::new(None),
            seek_gen: AtomicU64::new(0),
            volume: AtomicU32::new(volume.to_bits()),
            stop: AtomicBool::new(false),
            prebuffering: AtomicBool::new(false),
            stream_start_us: AtomicI64::new(0),
            has_video: AtomicBool::new(false),
            stream_ready: AtomicBool::new(false),
            events,
            audio_samples: AtomicU64::new(0),
            audio_rate: AtomicU32::new(0),
            vpkts_dropped: AtomicU64::new(0),
            vframes_decoded: AtomicU64::new(0),
            vframes_presented: AtomicU64::new(0),
            vframes_dup_pts: AtomicU64::new(0),
            h5e_markers: AtomicU64::new(0),
            aq: AtomicU64::new(0),
            apkts_in: AtomicU64::new(0),
            audio_underruns: AtomicU64::new(0),
            force_still: AtomicBool::new(false),
            wake_lock: Mutex::new(()),
            wake_cv: Condvar::new(),
            frame_pool: FramePool::new(),
            pending: Mutex::new(None),
            pending_cv: Condvar::new(),
            display_w: AtomicU32::new(0),
            display_h: AtomicU32::new(0),
            abr_switch: Mutex::new(None),
            pending_audio_init: Mutex::new(None),
            audio_pts_bits: AtomicU64::new(0),
        }
    }

    /// FrameReady / Position 可丢（合批）；Opened / Ended / Error 尽量送达。
    fn send(&self, event: PlayerEvent) {
        if matches!(event, PlayerEvent::FrameReady | PlayerEvent::Position(_)) {
            let _ = self.events.try_send(event);
            return;
        }
        for _ in 0..64 {
            if self.events.try_send(event.clone()).is_ok() {
                return;
            }
            // 通道被 FrameReady 占满时短暂让出，等 UI 泵走
            thread::sleep(Duration::from_millis(1));
        }
        let _ = self.events.try_send(event);
    }

    fn take_seek(&self) -> Option<f64> {
        self.seek.lock().unwrap().take()
    }

    fn notify_wake(&self) {
        self.wake_cv.notify_all();
        self.pending_cv.notify_all();
    }

    /// 覆盖写入 pending；旧帧还回池。
    fn publish_pending(&self, frame: VideoFrame) {
        let old = {
            let mut slot = self.pending.lock().unwrap();
            slot.replace(frame)
        };
        if let Some(old) = old {
            self.frame_pool.give(old.data);
        }
        self.pending_cv.notify_all();
    }
}

/// 会话：持有共享状态，Drop 时置停止位。
struct Session {
    shared: Arc<Shared>,
    /// HLS 前瞻缓存（失败时为 None，demux 直连源站）。
    prefetch: Option<PrefetchSession>,
    /// 音频环水位（ABR / 预缓冲）。
    audio_level: AudioLevel,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.notify_wake();
    }
}

/// 播放引擎（对外 API）。
pub struct PlayerEngine {
    session: Mutex<Option<Session>>,
    events: Sender<PlayerEvent>,
    /// 递增打开代数：快速换源时丢弃过期的后台 open。
    open_gen: AtomicU64,
}

impl PlayerEngine {
    /// 创建引擎与事件接收端。`ffmpeg::init` 全局只执行一次。
    pub fn new() -> (Arc<Self>, async_channel::Receiver<PlayerEvent>) {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            if let Err(e) = ffmpeg::init() {
                eprintln!("FFmpeg 初始化失败: {e}");
            }
        });
        // capacity(1)：UI 只需知道「有更新」；慢时 FrameReady/Position 直接合批丢掉。
        let (tx, rx) = async_channel::bounded(1);
        (
            Arc::new(Self {
                session: Mutex::new(None),
                events: tx,
                open_gen: AtomicU64::new(0),
            }),
            rx,
        )
    }

    /// 打开新播放源（旧会话自动停止）。成功后引擎自动播放。
    ///
    /// 预取（拉 playlist / 改写 / 预热分片）在后台线程完成，避免 UI 回车后卡死。
    pub fn open(self: &Arc<Self>, url: &str, volume: f32) {
        // 停止并替换旧会话
        if let Some(old) = self.session.lock().unwrap().take() {
            drop(old);
        }

        let epoch = self.open_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let engine = Arc::clone(self);
        let url = url.to_string();
        thread::Builder::new()
            .name("player-open".into())
            .spawn(move || {
                if engine.open_gen.load(Ordering::SeqCst) != epoch {
                    return;
                }

                // HLS 前瞻缓存：改写 playlist → 本地文件；分片经本地代理命中磁盘缓存。
                // 打开失败时 demux 回退源站 URL（见 demux_thread）。
                let prefetch = PrefetchSession::start(&url).ok();
                if engine.open_gen.load(Ordering::SeqCst) != epoch {
                    return;
                }
                let demux_url = prefetch
                    .as_ref()
                    .map(|p| p.local_url().to_string())
                    .unwrap_or_else(|| url.clone());

                let shared = Arc::new(Shared::new(engine.events.clone(), volume));
                // 从设备启动那一刻就进入预缓冲：播放源就绪前声卡只输出静音、不消耗缓冲。
                shared.prebuffering.store(true, Ordering::Relaxed);
                // 无锁 SPSC 环 4s：解码写、cpal 读，互不抢 Mutex。
                let (audio_tx, audio_rx, audio_level) = audio::split_ring(4);

                // 音频设备在后台线程建立；失败则降级为无声视频（时钟走系统时间）。
                let audio_rate = audio::start(shared.clone(), audio_rx)
                    .ok()
                    .map(|p| p.sample_rate);
                shared
                    .audio_rate
                    .store(audio_rate.unwrap_or(0), Ordering::Relaxed);

                let (audio_init_tx, audio_init_rx) = std::sync::mpsc::sync_channel::<AudioInit>(1);
                // 音频队列 256 包 ≈ 6s，给分片下载抖动留余量。
                let (audio_pkts_tx, audio_pkts_rx) =
                    std::sync::mpsc::sync_channel::<ffmpeg::Packet>(256);

                let s = shared.clone();
                thread::Builder::new()
                    .name("player-present".into())
                    .spawn(move || present_thread(s))
                    .ok();
                let s = shared.clone();
                let level = audio_level.clone();
                thread::Builder::new()
                    .name("player-ticker".into())
                    .spawn(move || ticker_thread(s, level))
                    .ok();
                if std::env::var_os("M3U8_TRACE").is_some() {
                    let s = shared.clone();
                    let level = audio_level.clone();
                    thread::Builder::new()
                        .name("player-diag".into())
                        .spawn(move || {
                            while !s.stop.load(Ordering::Relaxed) {
                                println!(
                                    "[diag] pos={:5.2}s ring={:5.2}s aq={:3} ain={:5} under={}",
                                    s.clock.position(),
                                    level.get() as f64
                                        / (s.audio_rate.load(Ordering::Relaxed).max(1) as f64 * 2.0),
                                    s.aq.load(Ordering::Relaxed),
                                    s.apkts_in.load(Ordering::Relaxed),
                                    s.audio_underruns.load(Ordering::Relaxed),
                                );
                                thread::sleep(Duration::from_millis(500));
                            }
                        })
                        .ok();
                }
                let s = shared.clone();
                thread::Builder::new()
                    .name("player-audio-decode".into())
                    .spawn(move || {
                        audio_decode_thread(audio_init_rx, audio_pkts_rx, audio_tx, s)
                    })
                    .ok();
                let s = shared.clone();
                let origin_url = url;
                thread::Builder::new()
                    .name("player-demux".into())
                    .spawn(move || {
                        demux_thread(demux_url, origin_url, s, audio_init_tx, audio_pkts_tx)
                    })
                    .ok();

                if engine.open_gen.load(Ordering::SeqCst) != epoch {
                    shared.stop.store(true, Ordering::Relaxed);
                    return;
                }
                *engine.session.lock().unwrap() = Some(Session {
                    shared,
                    prefetch,
                    audio_level,
                });
            })
            .ok();
    }

    /// UI 上报画面区 backing 尺寸（逻辑像素 × DPI），供缩放目标使用。
    pub fn set_display_size(&self, width: u32, height: u32) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            s.shared.display_w.store(width.max(2), Ordering::Relaxed);
            s.shared.display_h.store(height.max(2), Ordering::Relaxed);
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            let sh = &s.shared;
            // 直播长暂停后恢复：若已落后 live edge 过多，直接跳到边缘，
            // 避免继续播放暂停期间囤积的过期缓冲。
            if !paused {
                if let Some(p) = &s.prefetch
                    && p.is_live()
                    && let Some(edge) = p.live_edge()
                {
                    let pos = sh.clock.position();
                    // 目标延迟约等于直播前瞻窗；落后更多则视为过期。
                    const LIVE_RESUME_LAG_SECS: f64 = 15.0;
                    if edge - pos > LIVE_RESUME_LAG_SECS {
                        // 略早于 edge，给解码留一点缓冲（约 2s）。
                        let target = (edge - 2.0).max(0.0);
                        *sh.seek.lock().unwrap() = Some(target);
                        sh.seeking.store(true, Ordering::Relaxed);
                        sh.clock.reset(target);
                        p.set_position(target);
                    }
                }
            }
            sh.paused.store(paused, Ordering::Relaxed);
            // 预缓冲期间时钟由 ticker 负责开播，这里不能把它提前启动
            // （否则开头那段静音会把时钟推快，音画永久错位）。
            if paused || !sh.prebuffering.load(Ordering::Relaxed) {
                sh.clock.set_playing(!paused);
            }
            sh.notify_wake();
        }
    }

    pub fn set_volume(&self, volume: f32) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            s.shared
                .volume
                .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// 请求 seek（秒）。立即重置时钟让 UI 响应；解码线程实际执行 seek。
    pub fn seek(&self, secs: f64) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            *s.shared.seek.lock().unwrap() = Some(secs);
            s.shared.seeking.store(true, Ordering::Relaxed);
            s.shared.clock.reset(secs);
            if let Some(p) = &s.prefetch {
                p.set_position(secs);
            }
            s.shared.notify_wake();
        }
    }

    /// 同步播放位置到预取窗口；欠载时让路；可能触发 ABR 切变体。
    pub fn hint_prefetch(&self, pos: f64, underruns: u64) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            let rate = s.shared.audio_rate.load(Ordering::Relaxed).max(1) as f64;
            let ring_secs = s.audio_level.get() as f64 / (rate * 2.0);
            if let Some(p) = &s.prefetch {
                if let Some(url) = p.on_playback_stats(pos, underruns, ring_secs) {
                    *s.shared.abr_switch.lock().unwrap() = Some(url);
                    s.shared.notify_wake();
                }
            }
        }
    }

    /// 已缓冲区间（供进度条绘制）。
    pub fn buffered_ranges(&self) -> Vec<TimeRange> {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.prefetch.as_ref().map(|p| p.buffered_ranges()))
            .unwrap_or_default()
    }

    /// 取走最新一帧（调用方负责转换为可绘制图像）。
    pub fn take_frame(&self) -> Option<VideoFrame> {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.shared.latest.lock().unwrap().take())
    }

    pub fn stop(&self) {
        if let Some(old) = self.session.lock().unwrap().take() {
            drop(old);
        }
    }

    /// 诊断：实际音频采样率（0 = 无音频设备/系统时钟）。
    pub fn debug_audio_rate(&self) -> u32 {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.shared.audio_rate.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// 诊断：已解码并入环形缓冲的音频样本总数。
    pub fn debug_audio_samples(&self) -> u64 {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.shared.audio_samples.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// 诊断：(丢视频包, 解码帧, 展示帧, 重复/乱序帧)。
    pub fn debug_video_stats(&self) -> (u64, u64, u64, u64) {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| {
                let sh = &s.shared;
                (
                    sh.vpkts_dropped.load(Ordering::Relaxed),
                    sh.vframes_decoded.load(Ordering::Relaxed),
                    sh.vframes_presented.load(Ordering::Relaxed),
                    sh.vframes_dup_pts.load(Ordering::Relaxed),
                )
            })
            .unwrap_or((0, 0, 0, 0))
    }

    /// 诊断：音频欠载（声卡回调没拿到数据）次数。
    pub fn debug_audio_underruns(&self) -> u64 {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.shared.audio_underruns.load(Ordering::Relaxed))
            .unwrap_or(0)
    }
}

impl Drop for PlayerEngine {
    fn drop(&mut self) {
        if let Some(old) = self.session.lock().unwrap().take() {
            drop(old);
        }
    }
}

// ---------------------------------------------------------------------------
// 线程实现
// ---------------------------------------------------------------------------

/// 视频流初始化参数（解码线程据此创建解码器）。
type VideoInit = (usize, ffmpeg::Rational, i64, Parameters);
/// 音频流初始化参数。
type AudioInit = (usize, ffmpeg::Rational, i64, Parameters);

/// 选择视频（像素数最大、其次码率）与音频（声道数最多、其次码率）流。
fn select_streams(input: &ffmpeg::format::context::Input) -> (Option<VideoInit>, Option<AudioInit>) {
    struct Cand {
        init: (usize, ffmpeg::Rational, i64, Parameters),
        score: i64,
    }
    let mut videos: Vec<Cand> = Vec::new();
    let mut audios: Vec<Cand> = Vec::new();

    for stream in input.streams() {
        let params = stream.parameters();
        let medium = params.medium();
        if medium != Type::Video && medium != Type::Audio {
            continue;
        }
        let (w, h, br, ch) = unsafe {
            let p = params.as_ptr();
            (
                (*p).width as i64,
                (*p).height as i64,
                (*p).bit_rate as i64,
                (*p).ch_layout.nb_channels as i64,
            )
        };
        let score = if medium == Type::Video {
            w * h * 1000 + br / 1000
        } else {
            ch * 1_000_000 + br / 1000
        };
        let cand = Cand {
            init: (
                stream.index(),
                stream.time_base(),
                stream.start_time(),
                params,
            ),
            score,
        };
        if medium == Type::Video {
            videos.push(cand);
        } else {
            audios.push(cand);
        }
    }

    let best = |v: Vec<Cand>| {
        v.into_iter()
            .max_by_key(|c| c.score)
            .map(|c| c.init)
    };
    (best(videos), best(audios))
}

/// 把用不到的流标记为 AVDISCARD_ALL，阻止 HLS 解复用器继续读取它们的分片。
fn discard_others(
    input: &mut ffmpeg::format::context::Input,
    vindex: usize,
    aindex: Option<usize>,
) {
    for mut stream in input.streams_mut() {
        let idx = stream.index();
        if idx == vindex || Some(idx) == aindex {
            continue;
        }
        unsafe {
            (*stream.as_mut_ptr()).discard = ffmpeg::ffi::AVDiscard::AVDISCARD_ALL;
        }
    }
}

fn open_input(
    u: &str,
    shared: &Arc<Shared>,
    tight_probe: bool,
) -> Result<ffmpeg::format::context::Input, ffmpeg::Error> {
    let stop_flag = shared.clone();
    let mut options = ffmpeg::Dictionary::new();
    if tight_probe {
        // 快速打开：HLS master 多变体时默认探测会把所有变体扫一遍。
        options.set("analyzeduration", "1500000");
        options.set("probesize", "2000000");
    }
    options.set(
        "protocol_whitelist",
        "file,http,https,tcp,tls,crypto,data",
    );
    options.set("allowed_extensions", "ALL");
    options.set("allowed_segment_extensions", "ALL");
    options.set("extension_picky", "0");
    // LL / 低延迟：尽量靠近 live edge（点播有 ENDLIST 时无效）。
    options.set("live_start_index", "-1");
    ffmpeg::format::input_with_interrupt_and_dictionary(
        u,
        move || stop_flag.stop.load(Ordering::Relaxed),
        options,
    )
}

/// 先紧探测；失败再用默认探测；仍失败则回退 fallback_url 同样两级。
fn open_input_resilient(
    url: &str,
    fallback_url: &str,
    shared: &Arc<Shared>,
) -> Result<ffmpeg::format::context::Input, String> {
    match open_input(url, shared, true) {
        Ok(i) => return Ok(i),
        Err(e) => {
            if let Ok(i) = open_input(url, shared, false) {
                return Ok(i);
            }
            if url != fallback_url {
                if let Ok(i) = open_input(fallback_url, shared, true) {
                    return Ok(i);
                }
                if let Ok(i) = open_input(fallback_url, shared, false) {
                    return Ok(i);
                }
                return Err(format!(
                    "无法打开播放源（紧/默认探测均失败，回退亦失败）：{e}"
                ));
            }
            Err(format!("无法打开播放源（紧/默认探测均失败）：{e}"))
        }
    }
}

fn demux_thread(
    url: String,
    fallback_url: String,
    shared: Arc<Shared>,
    audio_init_tx: SyncSender<AudioInit>,
    audio_pkts_tx: SyncSender<ffmpeg::Packet>,
) {
    let mut url = url;
    let mut fallback_url = fallback_url;
    let mut audio_inited = false;
    let mut first_open = true;

    'reload: loop {
    let mut input = match open_input_resilient(&url, &fallback_url, &shared) {
        Ok(i) => i,
        Err(msg) => {
            if !shared.stop.load(Ordering::Relaxed) {
                shared.send(PlayerEvent::Error(msg));
            }
            return;
        }
    };

    // 选择最佳视频/音频流：master playlist 里 ffmpeg 默认取第一条（可能是最低清），
    // 这里按像素数选最高的视频变体（DESIGN：master → 自动选最高码率 variant）。
    let (vinfo, ainfo) = select_streams(&input);
    let vindex: Option<usize> = vinfo.as_ref().map(|v| v.0);
    let aindex: Option<usize> = ainfo.as_ref().map(|a| a.0);

    // 丢弃未使用的流：HLS 的 master 播放列表会让解复用器同时读取所有变体，
    // 未丢弃时会持续下载其余码率（抢带宽 + 每个分片边界阻塞 ~1s，实测明显卡顿）。
    if let Some(vi) = vindex {
        discard_others(&mut input, vi, aindex);
    }

    // 无音频设备时不启用音频：主时钟退化为系统时钟，视频无声播放。
    let has_audio = ainfo.is_some() && shared.audio_rate.load(Ordering::Relaxed) > 0;
    if vinfo.is_none() && !has_audio {
        if !shared.stop.load(Ordering::Relaxed) {
            shared.send(PlayerEvent::Error("未找到可播放的音频/视频流".into()));
        }
        return;
    }

    let has_video = vinfo.is_some();

    // 流起始时间（AV_TIME_BASE 微秒）：seek 需要把「播放位置」换算成流的绝对时间线。
    // 例如 bipbop 的视频/音频都从 9.9s 开始，直接 seek(secs) 会整体偏差 ~10s。
    let start_us = vinfo
        .as_ref()
        .or(ainfo.as_ref())
        .map(|(_, tb, start, _)| {
            if *start == i64::MIN {
                0
            } else {
                {
                    use ffmpeg::Rescale;
                    (*start).rescale(*tb, ffmpeg::Rational::new(1, 1_000_000))
                }
            }
        })
        .unwrap_or(0);
    shared.stream_start_us.store(start_us, Ordering::Relaxed);
    shared.has_video.store(has_video, Ordering::Relaxed);

    let resume_pos = if first_open {
        0.0
    } else {
        shared.clock.position()
    };
    // 时钟：有音频用音频主时钟，否则系统时钟
    if has_audio {
        shared.clock.set_audio_rate(shared.audio_rate.load(Ordering::Relaxed));
    }
    shared.clock.reset(resume_pos);
    // 有音频时先进入预缓冲：时钟不动、声卡不消耗，等攒够 0.5s 音频再由
    // 位置上报线程开播（否则开头的静音段会让时钟先跑，音画永久错位）。
    shared
        .prebuffering
        .store(true, Ordering::Relaxed);
    shared.clock.set_playing(false);

    // 视频就地解码（尽量挂硬件加速）；音频参数交给音频解码线程。
    let mut video_pipe: Option<VideoPipeline> = None;
    if let Some((_idx, tb, start, parameters)) = vinfo {
        match open_video_decoder(parameters) {
            Some(decoder) => {
                video_pipe = Some(VideoPipeline::new(tb, start, decoder));
            }
            None => {
                eprintln!("无法创建视频解码器");
                if !has_audio {
                    shared.send(PlayerEvent::Error("无法创建视频解码器".into()));
                    return;
                }
                shared.has_video.store(false, Ordering::Relaxed);
            }
        }
    }
    if let Some(init) = ainfo {
        if has_audio {
            if !audio_inited {
                if audio_init_tx.send(init).is_err() {
                    return;
                }
                audio_inited = true;
            } else {
                *shared.pending_audio_init.lock().unwrap() = Some(init);
                shared.notify_wake();
            }
        }
    }

    if !first_open && resume_pos > 0.05 {
        do_seek(&mut input, resume_pos, &shared);
    }

    let duration = {
        let d = input.duration();
        (d > 0).then(|| d as f64 / 1_000_000.0)
    };
    shared.stream_ready.store(true, Ordering::Relaxed);
    if first_open {
        shared.send(PlayerEvent::Opened {
            duration,
            has_video: video_pipe.is_some(),
        });
        first_open = false;
    }

    // 解复用主循环：视频就地解码 → pending 单槽；音频包路由到解码线程。
    let trace = std::env::var_os("M3U8_TRACE").is_some();
    let mut n = 0u64;
    let mut drop_until_key = false;
    let mut last_epoch = shared.seek_gen.load(Ordering::Relaxed);
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        // ABR：切到新变体 URL，重开 demux。
        if let Some(next_url) = shared.abr_switch.lock().unwrap().take() {
            if let Some(pipe) = video_pipe.as_mut() {
                pipe.flush_decoder();
            }
            url = next_url;
            fallback_url = url.clone();
            continue 'reload;
        }
        // seek 必须先于暂停：暂停拖进度条时仍要定位，并刷一帧静帧。
        if let Some(secs) = shared.take_seek() {
            do_seek(&mut input, secs, &shared);
            drop_until_key = false;
            last_epoch = shared.seek_gen.load(Ordering::Relaxed);
            if let Some(pipe) = video_pipe.as_mut() {
                pipe.flush_decoder();
                pipe.last_pts = 0.0;
            }
            // 清 pending
            if let Some(old) = shared.pending.lock().unwrap().take() {
                shared.frame_pool.give(old.data);
            }
            if shared.paused.load(Ordering::Relaxed) {
                if let Some(pipe) = video_pipe.as_mut() {
                    pump_still_after_seek(&mut input, vindex, pipe, &shared, last_epoch);
                }
            }
            continue;
        }
        let epoch = shared.seek_gen.load(Ordering::Relaxed);
        if epoch != last_epoch {
            last_epoch = epoch;
            if let Some(pipe) = video_pipe.as_mut() {
                pipe.flush_decoder();
                pipe.last_pts = 0.0;
            }
        }
        if shared.paused.load(Ordering::Relaxed) {
            let guard = shared.wake_lock.lock().unwrap();
            let _ = shared
                .wake_cv
                .wait_timeout(guard, Duration::from_millis(50))
                .unwrap();
            continue;
        }

        let t0 = std::time::Instant::now();
        let next = input.packets().next();
        let read_ms = t0.elapsed().as_millis();
        let Some((stream, packet)) = next else {
            break; // EOF
        };
        if trace && read_ms > 200 {
            eprintln!(
                "[demux] 读包耗时 {read_ms}ms（包 #{n}, pos={:.2}s）",
                shared.clock.position()
            );
        }
        n += 1;
        let idx = stream.index();
        if Some(idx) == vindex {
            if drop_until_key {
                if !packet.is_key() {
                    shared.vpkts_dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                drop_until_key = false;
            }
            if let Some(pipe) = video_pipe.as_mut() {
                pipe.decode(&packet, &shared, last_epoch);
            }
        } else if Some(idx) == aindex {
            send_audio_packet(&audio_pkts_tx, packet, &shared);
        }
        // 其余流忽略
    }

    if let Some(pipe) = video_pipe.as_mut() {
        pipe.flush(&shared, last_epoch);
    }
    if !shared.stop.load(Ordering::Relaxed) {
        shared.clock.set_playing(false);
        shared.send(PlayerEvent::Ended);
    }
    return;
    } // 'reload
}

fn open_video_decoder(parameters: Parameters) -> Option<ffmpeg::decoder::Video> {
    let mut ctx = ffmpeg::codec::context::Context::from_parameters(parameters).ok()?;
    let _ = hw::try_attach_hwaccel(&mut ctx);
    ctx.decoder().video().ok()
}

/// 暂停态 seek 后：读到下一个视频关键帧并解码，经 `force_still` 刷新静帧。
fn pump_still_after_seek(
    input: &mut ffmpeg::format::context::Input,
    vindex: Option<usize>,
    pipe: &mut VideoPipeline,
    shared: &Shared,
    epoch: u64,
) {
    let Some(vindex) = vindex else {
        return;
    };
    shared.force_still.store(true, Ordering::Relaxed);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        if shared.seek.lock().unwrap().is_some() {
            break;
        }
        let Some((stream, packet)) = input.packets().next() else {
            break;
        };
        if stream.index() != vindex {
            continue;
        }
        if !packet.is_key() {
            shared.vpkts_dropped.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        pipe.decode(&packet, shared, epoch);
        return;
    }
    shared.force_still.store(false, Ordering::Relaxed);
}

/// 把音频包送入音频解码线程（主时钟，绝不丢）；满时 Condvar 等待。
fn send_audio_packet(
    tx: &SyncSender<ffmpeg::Packet>,
    mut packet: ffmpeg::Packet,
    shared: &Shared,
) {
    loop {
        if shared.stop.load(Ordering::Relaxed) || shared.seeking.load(Ordering::Relaxed) {
            return;
        }
        if shared.paused.load(Ordering::Relaxed) {
            let guard = shared.wake_lock.lock().unwrap();
            let _ = shared
                .wake_cv
                .wait_timeout(guard, Duration::from_millis(50))
                .unwrap();
            continue;
        }
        match tx.try_send(packet) {
            Ok(()) => {
                shared.aq.fetch_add(1, Ordering::Relaxed);
                shared.apkts_in.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(TrySendError::Full(p)) => {
                packet = p;
                let guard = shared.wake_lock.lock().unwrap();
                let _ = shared
                    .wake_cv
                    .wait_timeout(guard, Duration::from_millis(4))
                    .unwrap();
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// 音频解码线程：主时钟来源，SPSC 环被 cpal 排空。
fn audio_decode_thread(
    init_rx: Receiver<AudioInit>,
    pkts_rx: Receiver<ffmpeg::Packet>,
    mut producer: AudioProducer,
    shared: Arc<Shared>,
) {
    let Ok((_index, tb, start, parameters)) = init_rx.recv() else {
        return;
    };
    let rate = shared.audio_rate.load(Ordering::Relaxed);
    if rate == 0 {
        return;
    }
    let Some(decoder) = ffmpeg::codec::context::Context::from_parameters(parameters)
        .ok()
        .and_then(|ctx| ctx.decoder().audio().ok())
    else {
        eprintln!("无法创建音频解码器");
        return;
    };
    let mut pipe = AudioPipeline::new(decoder, rate, tb, start);
    let mut last_epoch = shared.seek_gen.load(Ordering::Relaxed);

    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        // ABR 重开：换新的音频解码器参数。
        if let Some((_idx, tb, start, parameters)) =
            shared.pending_audio_init.lock().unwrap().take()
        {
            if let Some(decoder) = ffmpeg::codec::context::Context::from_parameters(parameters)
                .ok()
                .and_then(|ctx| ctx.decoder().audio().ok())
            {
                pipe = AudioPipeline::new(decoder, rate, tb, start);
                producer.request_flush();
                while pkts_rx.try_recv().is_ok() {}
                shared.notify_wake();
            }
        }
        let epoch = shared.seek_gen.load(Ordering::Relaxed);
        if epoch != last_epoch {
            last_epoch = epoch;
            pipe.flush_decoder();
            producer.request_flush();
            while pkts_rx.try_recv().is_ok() {}
            shared.notify_wake();
            continue;
        }
        match pkts_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(packet) => {
                pipe.decode(&packet, &shared, &mut producer);
                shared.aq.fetch_sub(1, Ordering::Relaxed);
                shared.notify_wake(); // 可能解除 demux 在音频队列满上的等待
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    pipe.flush(&shared, &mut producer);
}

/// seek：解复用层只负责定位与纪元递增；解码器冲刷由各自解码线程按纪元执行。
fn do_seek(input: &mut ffmpeg::format::context::Input, secs: f64, shared: &Shared) {
    // 播放位置（0 起）→ 流的绝对时间线（加起始时间）
    let start_us = shared.stream_start_us.load(Ordering::Relaxed);
    let ts = start_us + (secs.max(0.0) * 1_000_000.0) as i64;
    let _ = input.seek(ts, ..);
    // 先升纪元，再清计数：解码/展示侧看到新纪元后丢弃旧帧，避免把 seek 前的
    // 解码帧算进「已有视频」而提前结束预缓冲。
    shared.seek_gen.fetch_add(1, Ordering::Relaxed);
    shared.vframes_decoded.store(0, Ordering::Relaxed);
    shared.vframes_presented.store(0, Ordering::Relaxed);
    if let Some(old) = shared.latest.lock().unwrap().take() {
        shared.frame_pool.give(old.data);
    }
    if let Some(old) = shared.pending.lock().unwrap().take() {
        shared.frame_pool.give(old.data);
    }
    shared.seeking.store(false, Ordering::Relaxed);
    shared.clock.reset(secs);
    shared.notify_wake();
    // 有音频时重新攒一点缓冲再开播，避免 seek 后开头一段静音把时钟推快。
    // 同时必须等 seek 后的首帧视频解码出来（vframes_decoded 已清零），否则时钟
    // 会先跑、关键帧之前的视频 PTS 落后被展示线程整段丢弃 → 有声无画。
    let has_audio = shared.audio_rate.load(Ordering::Relaxed) > 0;
    if has_audio {
        shared.prebuffering.store(true, Ordering::Relaxed);
        shared.clock.set_playing(false);
    }
    shared.send(PlayerEvent::Position(secs));
}

/// 视频管线：解码 + 缩放 BGRA + 节流发送。
struct VideoPipeline {
    decoder: ffmpeg::decoder::Video,
    scaler: Option<Scaler>,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out: VideoRaw,
    norm: PtsNormalizer,
    last_pts: f64,
    /// 已扫描 h5e 标记的视频包数（只扫描开头若干包）。
    h5e_scanned: u32,
}

impl VideoPipeline {
    fn new(tb: ffmpeg::Rational, start: i64, decoder: ffmpeg::decoder::Video) -> Self {
        Self {
            decoder,
            scaler: None,
            src_w: 0,
            src_h: 0,
            dst_w: 0,
            dst_h: 0,
            out: VideoRaw::empty(),
            norm: PtsNormalizer::new(tb, start),
            last_pts: 0.0,
            h5e_scanned: 0,
        }
    }

    fn decode(&mut self, packet: &ffmpeg::Packet, shared: &Shared, epoch: u64) {
        // 央视 h5e 加密流检测：视频 NAL type 25 且首字节 1 即加密标记。
        if self.h5e_scanned < 400 {
            self.h5e_scanned += 1;
            if is_h5e_packet(packet) && shared.h5e_markers.fetch_add(1, Ordering::Relaxed) >= 2 {
                shared.send(PlayerEvent::Error(
                    "该视频是央视 h5e 加密流，标准解码器只会出现花屏（不是本程序故障）。\
                     请在央视网页面观看；若需本地播放，请换用未加密的 m3u8 链接。"
                        .into(),
                ));
                shared.stop.store(true, Ordering::Relaxed);
                shared.notify_wake();
                return;
            }
        }
        if self.decoder.send_packet(packet).is_err() {
            return;
        }
        loop {
            let mut frame = VideoRaw::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            let frame = hw::download_if_hw(frame);
            self.emit(frame, shared, epoch);
        }
    }

    fn emit(&mut self, frame: VideoRaw, shared: &Shared, epoch: u64) {
        if shared.seek_gen.load(Ordering::Relaxed) != epoch {
            return;
        }
        let (w, h) = (frame.width(), frame.height());
        if w == 0 || h == 0 {
            return;
        }
        let pts = frame
            .timestamp()
            .or_else(|| frame.pts())
            .map(|p| self.norm.norm(p))
            .unwrap_or_else(|| self.last_pts + 0.033)
            .max(0.0);
        let mut pts = pts;
        let clock = shared.clock.position();
        if shared.vframes_decoded.load(Ordering::Relaxed) == 0 {
            if (pts - clock).abs() > 0.25 {
                self.norm.shift(clock - pts);
                pts = clock;
            }
        } else if shared.clock.playing() && pts < clock - 3.0 {
            self.norm.shift(clock - pts);
            pts = clock;
        }
        self.last_pts = pts;

        let dw_disp = shared.display_w.load(Ordering::Relaxed);
        let dh_disp = shared.display_h.load(Ordering::Relaxed);
        let (dw, dh) = fit_size(w, h, dw_disp, dh_disp);
        let fmt = frame.format();
        let need_rebuild = self.scaler.is_none()
            || self.src_w != w
            || self.src_h != h
            || self.dst_w != dw
            || self.dst_h != dh;
        if need_rebuild && !self.rebuild(fmt, w, h, dw, dh, &frame) {
            return;
        }
        if let Err(e) = self.scaler.as_mut().unwrap().run(&frame, &mut self.out) {
            if matches!(e, ffmpeg::Error::InputChanged) {
                if !self.rebuild(fmt, w, h, dw, dh, &frame) {
                    return;
                }
                if self.scaler.as_mut().unwrap().run(&frame, &mut self.out).is_err() {
                    return;
                }
            } else {
                return;
            }
        }

        let Some(data) = frame::copy_bgra_plane(
            self.out.data(0),
            self.out.stride(0),
            self.dst_w,
            self.dst_h,
            &shared.frame_pool,
        ) else {
            return;
        };

        let vf = VideoFrame {
            data,
            width: self.dst_w,
            height: self.dst_h,
            pts,
        };
        if publish_decoded_frame(vf, shared, epoch) {
            shared.vframes_decoded.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn rebuild(
        &mut self,
        src_fmt: Pixel,
        w: u32,
        h: u32,
        dw: u32,
        dh: u32,
        sample: &VideoRaw,
    ) -> bool {
        // 同源直通时 LANCZOS 成本可忽略；缩小时画质明显优于双线性。
        let scaler = match Scaler::get(src_fmt, w, h, Pixel::BGRA, dw, dh, Flags::LANCZOS) {
            Ok(s) => s,
            Err(_) => match Scaler::get(src_fmt, w, h, Pixel::BGRA, dw, dh, Flags::BICUBIC) {
                Ok(s) => s,
                Err(_) => return false,
            },
        };
        self.scaler = Some(scaler);
        if let Some(s) = self.scaler.as_ref() {
            apply_colorspace_details(s, sample);
        }
        self.src_w = w;
        self.src_h = h;
        self.dst_w = dw;
        self.dst_h = dh;
        self.out = VideoRaw::empty();
        true
    }

    fn flush_decoder(&mut self) {
        self.decoder.flush();
    }

    fn flush(&mut self, shared: &Shared, epoch: u64) {
        if self.decoder.send_eof().is_err() {
            return;
        }
        loop {
            let mut frame = VideoRaw::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            let frame = hw::download_if_hw(frame);
            self.emit(frame, shared, epoch);
        }
    }
}

/// 基础色域：把源 YUV 矩阵/范围告诉 swscale（含 BT.2020）；PQ 完整 tone-map 仍待后续。
fn apply_colorspace_details(scaler: &Scaler, frame: &VideoRaw) {
    use ffmpeg::util::color::{Range, Space};
    unsafe {
        let src_cs = match frame.color_space() {
            Space::BT709 => ffmpeg::ffi::SWS_CS_ITU709,
            Space::FCC => ffmpeg::ffi::SWS_CS_FCC,
            Space::BT470BG | Space::SMPTE170M => ffmpeg::ffi::SWS_CS_SMPTE170M,
            Space::SMPTE240M => ffmpeg::ffi::SWS_CS_SMPTE240M,
            Space::BT2020NCL | Space::BT2020CL => ffmpeg::ffi::SWS_CS_BT2020,
            _ => ffmpeg::ffi::SWS_CS_DEFAULT,
        };
        let src_range = match frame.color_range() {
            Range::JPEG => 1,
            _ => 0,
        };
        let inv = ffmpeg::ffi::sws_getCoefficients(src_cs);
        let table = ffmpeg::ffi::sws_getCoefficients(ffmpeg::ffi::SWS_CS_ITU709);
        if inv.is_null() || table.is_null() {
            return;
        }
        // BGRA 输出按 studio→full 由 swscale 处理；brightness/contrast/sat=1<<16。
        let _ = ffmpeg::ffi::sws_setColorspaceDetails(
            scaler.as_ptr() as *mut _,
            inv,
            src_range,
            table,
            1, // dst full range for BGRA
            0,
            1 << 16,
            1 << 16,
        );
    }
}

/// 音频管线：解码 + 重采样为立体声 f32 + 压入 SPSC 环。
struct AudioPipeline {
    decoder: ffmpeg::decoder::Audio,
    resampler: Option<Resampler>,
    src_fmt: Sample,
    src_layout: ChannelLayout,
    src_rate: u32,
    dst_rate: u32,
    tb: ffmpeg::Rational,
    start: i64,
    last_drift_check: std::time::Instant,
}

impl AudioPipeline {
    fn new(
        decoder: ffmpeg::decoder::Audio,
        dst_rate: u32,
        tb: ffmpeg::Rational,
        start: i64,
    ) -> Self {
        Self {
            decoder,
            resampler: None,
            src_fmt: Sample::None,
            src_layout: ChannelLayout::STEREO,
            src_rate: 0,
            dst_rate,
            tb,
            start,
            last_drift_check: std::time::Instant::now(),
        }
    }

    fn decode(&mut self, packet: &ffmpeg::Packet, shared: &Shared, producer: &mut AudioProducer) {
        if self.decoder.send_packet(packet).is_err() {
            return;
        }
        loop {
            let mut frame = AudioFrame::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            self.emit(&frame, shared, producer);
        }
    }

    fn emit(&mut self, frame: &AudioFrame, shared: &Shared, producer: &mut AudioProducer) {
        if !self.ensure_resampler(frame) {
            return;
        }
        let src_n = frame.samples();
        if src_n == 0 {
            return;
        }
        // 记录音频 PTS，供与主时钟比对做漂移补偿。
        if let Some(pts) = frame.timestamp().or_else(|| frame.pts()) {
            let secs = {
                use ffmpeg::Rescale;
                let start = if self.start == i64::MIN { 0 } else { self.start };
                let us = (pts - start).rescale(self.tb, ffmpeg::Rational::new(1, 1_000_000));
                us as f64 / 1_000_000.0
            };
            shared
                .audio_pts_bits
                .store(secs.to_bits(), Ordering::Relaxed);
            self.maybe_correct_drift(shared, secs);
        }
        let src_rate = frame.rate().max(1) as f64;
        let cap = (src_n as f64 * self.dst_rate as f64 / src_rate).ceil() as usize + 64;
        let mut out = AudioFrame::new(Sample::F32(SampleType::Packed), cap, ChannelLayout::STEREO);
        if self.resampler.as_mut().unwrap().run(frame, &mut out).is_err() {
            return;
        }
        if out.samples() == 0 {
            return;
        }
        let data = out.plane::<f32>(0);
        let n = producer.push_some(data, shared);
        if n > 0 {
            shared
                .audio_samples
                .fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    /// 每 ~2s 比对音频 PTS 与主时钟，微调 swr 补偿（±0.1% 量级）。
    fn maybe_correct_drift(&mut self, shared: &Shared, audio_pts: f64) {
        if self.last_drift_check.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_drift_check = std::time::Instant::now();
        if !shared.clock.playing() || shared.prebuffering.load(Ordering::Relaxed) {
            return;
        }
        let clock = shared.clock.position();
        let delta = audio_pts - clock;
        // 忽略过大跳变（seek 后）；只纠平稳漂移。
        if !(0.02..0.35).contains(&delta.abs()) {
            return;
        }
        let Some(resampler) = self.resampler.as_mut() else {
            return;
        };
        // sample_delta：在接下来约 2s 内消化偏差。
        let sample_delta = (delta * self.dst_rate as f64).round() as i32;
        let limit = (self.dst_rate as i32 / 5).max(1);
        let compensation = sample_delta.clamp(-limit, limit);
        unsafe {
            let _ = ffmpeg::ffi::swr_set_compensation(
                resampler.as_mut_ptr(),
                compensation,
                self.dst_rate as i32 * 2,
            );
        }
    }

    fn ensure_resampler(&mut self, frame: &AudioFrame) -> bool {
        let fmt = frame.format();
        let rate = frame.rate();
        let layout = frame.channel_layout();
        if self.resampler.is_some()
            && self.src_fmt == fmt
            && self.src_rate == rate
            && self.src_layout == layout
        {
            return true;
        }
        match Resampler::get(
            fmt,
            layout,
            rate,
            Sample::F32(SampleType::Packed),
            ChannelLayout::STEREO,
            self.dst_rate,
        ) {
            Ok(r) => {
                self.resampler = Some(r);
                self.src_fmt = fmt;
                self.src_layout = layout;
                self.src_rate = rate;
                true
            }
            Err(_) => {
                self.resampler = None;
                false
            }
        }
    }

    fn flush_decoder(&mut self) {
        self.decoder.flush();
    }

    fn flush(&mut self, shared: &Shared, producer: &mut AudioProducer) {
        if self.decoder.send_eof().is_err() {
            return;
        }
        loop {
            let mut frame = AudioFrame::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            self.emit(&frame, shared, producer);
        }
    }
}

/// demux 解出的帧：静帧直写 latest，否则进 pending 单槽。
fn publish_decoded_frame(frame: VideoFrame, shared: &Shared, epoch: u64) -> bool {
    if shared.stop.load(Ordering::Relaxed)
        || shared.seek_gen.load(Ordering::Relaxed) != epoch
    {
        shared.frame_pool.give(frame.data);
        return false;
    }
    if shared.force_still.swap(false, Ordering::Relaxed) {
        if let Some(old) = shared.latest.lock().unwrap().replace(frame) {
            shared.frame_pool.give(old.data);
        }
        shared.vframes_presented.fetch_add(1, Ordering::Relaxed);
        shared.send(PlayerEvent::FrameReady);
        return true;
    }
    shared.publish_pending(frame);
    true
}

/// 展示线程：从 pending 单槽取帧，按主时钟写入 latest。
fn present_thread(shared: Arc<Shared>) {
    let mut last_epoch = 0u64;
    let mut last_pts = f64::NEG_INFINITY;
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let epoch = shared.seek_gen.load(Ordering::Relaxed);
        if epoch != last_epoch {
            last_epoch = epoch;
            last_pts = f64::NEG_INFINITY;
            if let Some(old) = shared.pending.lock().unwrap().take() {
                shared.frame_pool.give(old.data);
            }
            continue;
        }
        if shared.paused.load(Ordering::Relaxed) && !shared.force_still.load(Ordering::Relaxed)
        {
            let guard = shared.wake_lock.lock().unwrap();
            let _ = shared
                .wake_cv
                .wait_timeout(guard, Duration::from_millis(50))
                .unwrap();
            continue;
        }

        let frame = {
            let mut slot = shared.pending.lock().unwrap();
            if slot.is_none() {
                let (guard, _) = shared
                    .pending_cv
                    .wait_timeout(slot, Duration::from_millis(50))
                    .unwrap();
                slot = guard;
            }
            slot.take()
        };
        let Some(frame) = frame else {
            continue;
        };
        if shared.seek_gen.load(Ordering::Relaxed) != last_epoch {
            shared.frame_pool.give(frame.data);
            continue;
        }

        // 等待到播放时刻（允许 10ms 提前）。
        let mut frame = frame;
        loop {
            if shared.stop.load(Ordering::Relaxed) {
                shared.frame_pool.give(frame.data);
                return;
            }
            if shared.paused.load(Ordering::Relaxed) {
                let guard = shared.wake_lock.lock().unwrap();
                let _ = shared
                    .wake_cv
                    .wait_timeout(guard, Duration::from_millis(50))
                    .unwrap();
                continue;
            }
            if shared.seek_gen.load(Ordering::Relaxed) != last_epoch {
                shared.frame_pool.give(frame.data);
                break;
            }
            // 等待期间 demux 又写入了更新的 pending：换用新帧，旧帧还池。
            if let Some(newer) = shared.pending.lock().unwrap().take() {
                shared.frame_pool.give(frame.data);
                frame = newer;
                continue;
            }
            let delta = frame.pts - shared.clock.position();
            if delta <= 0.010 {
                let frame_pts = frame.pts;
                if frame_pts <= last_pts {
                    shared.vframes_dup_pts.fetch_add(1, Ordering::Relaxed);
                }
                last_pts = frame_pts;
                if let Some(old) = shared.latest.lock().unwrap().replace(frame) {
                    shared.frame_pool.give(old.data);
                }
                shared.vframes_presented.fetch_add(1, Ordering::Relaxed);
                shared.send(PlayerEvent::FrameReady);
                break;
            }
            if delta < -0.5 {
                shared.frame_pool.give(frame.data);
                break;
            }
            let ms = (delta * 1000.0) as u64;
            let guard = shared.pending.lock().unwrap();
            let _ = shared
                .pending_cv
                .wait_timeout(guard, Duration::from_millis(ms.clamp(2, 20)))
                .unwrap();
        }
    }
}

/// 位置上报线程（同时负责结束预缓冲）。
fn ticker_thread(shared: Arc<Shared>, level: AudioLevel) {
    let rate = shared.audio_rate.load(Ordering::Relaxed).max(1) as f64;
    let has_audio = shared.audio_rate.load(Ordering::Relaxed) > 0;
    let prebuffer_samples = (rate * 0.5) as usize * 2; // 0.5s 立体声
    let mut since_position = Duration::ZERO;
    let mut prebuffer_ms = 0u64;
    let tick = Duration::from_millis(100);
    while !shared.stop.load(Ordering::Relaxed) {
        if shared.prebuffering.load(Ordering::Relaxed) {
            if shared.stream_ready.load(Ordering::Relaxed) {
                prebuffer_ms += tick.as_millis() as u64;
                let audio_ok = !has_audio || level.get() >= prebuffer_samples;
                let video_ok = !shared.has_video.load(Ordering::Relaxed)
                    || shared.vframes_decoded.load(Ordering::Relaxed) > 0;
                if (audio_ok && video_ok) || prebuffer_ms >= 3000 {
                    shared.prebuffering.store(false, Ordering::Relaxed);
                    if !shared.paused.load(Ordering::Relaxed) {
                        shared.clock.set_playing(true);
                    }
                    shared.notify_wake();
                }
            }
        } else {
            prebuffer_ms = 0;
        }
        since_position += tick;
        if since_position >= Duration::from_millis(250) {
            since_position = Duration::ZERO;
            shared.send(PlayerEvent::Position(shared.clock.position()));
        }
        thread::sleep(tick);
    }
}

/// 时间戳归一化：把流内 pts（相对 start_time）换算为秒。
struct PtsNormalizer {
    tb: f64,
    offset: Option<i64>,
}

impl PtsNormalizer {
    fn new(tb: ffmpeg::Rational, start: i64) -> Self {
        let tb = tb.numerator() as f64 / tb.denominator().max(1) as f64;
        let offset = if start == i64::MIN { None } else { Some(start) };
        Self { tb, offset }
    }

    fn norm(&mut self, pts: i64) -> f64 {
        let offset = *self.offset.get_or_insert(pts);
        (pts - offset) as f64 * self.tb
    }

    /// 把整条时间线平移 `secs` 秒（首帧对齐用）。
    fn shift(&mut self, secs: f64) {
        if let Some(o) = self.offset {
            let ticks = (secs / self.tb).round() as i64;
            self.offset = Some(o - ticks);
        }
    }
}

/// 央视 h5e 加密标记：Annex-B 起始码后的 NAL 头 `0x79`（type 25）且下一字节为 `1`
/// （`h5e` 播放器用 NAL 25 携带「本段视频已加密」开关）。音频不受影响。
fn is_h5e_packet(packet: &ffmpeg::Packet) -> bool {
    let Some(data) = packet.data() else {
        return false;
    };
    // 极简子串搜索：00 00 01 79 01
    data.windows(5)
        .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] == 0x79 && w[4] == 1)
}

/// 缩放目标：不超过源分辨率、不超过画面区 backing 尺寸；源 ≤ 屏幕时直通。
fn fit_size(src_w: u32, src_h: u32, disp_w: u32, disp_h: u32) -> (u32, u32) {
    let (sw, sh) = (src_w.max(2), src_h.max(2));
    if disp_w < 2 || disp_h < 2 {
        return ((sw & !1).max(2), (sh & !1).max(2));
    }
    // Contain：等比装入画面区，且永不放大超过源。
    let scale = (disp_w as f64 / sw as f64)
        .min(disp_h as f64 / sh as f64)
        .min(1.0);
    let dw = ((sw as f64 * scale) as u32 & !1).max(2);
    let dh = ((sh as f64 * scale) as u32 & !1).max(2);
    (dw, dh)
}

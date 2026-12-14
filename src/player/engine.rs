//! 播放引擎：FFmpeg demux/decode + swscale/swresample + cpal 输出（DESIGN §3.2/§5.4）。
//!
//! 线程划分（会话）：
//! - `demux_thread`：打开源、读包、**只路由**数据到解码通道，处理 seek/EOS。
//!   视频包满则丢（视频是从，可丢帧），音频包满则短暂等待（主时钟绝不丢）。
//! - `video_decode_thread`：解码 + swscale → BGRA 帧（可安全阻塞，独立于音频）。
//! - `audio_decode_thread`：解码 + swresample → 环形缓冲（主时钟来源）。
//! - `present_thread`：按主时钟节拍把视频帧放入「最新帧」槽，并上报 FrameReady。
//! - `ticker_thread`：每 250ms 上报 Position。
//! - `audio-output`（audio.rs）：cpal 回调推进主时钟。

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Once};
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

use super::audio::{self, AudioRing};
use super::clock::Clock;
use super::frame::VideoFrame;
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
    /// 诊断：视频包因队列满被丢弃的数量。
    pub vpkts_dropped: AtomicU64,
    /// 诊断：已解码视频帧数。
    pub vframes_decoded: AtomicU64,
    /// 诊断：已展示视频帧数。
    pub vframes_presented: AtomicU64,
    /// 诊断：展示时 pts 非递增（重复/乱序）的帧数。
    pub vframes_dup_pts: AtomicU64,
    /// 央视 h5e 加密标记计数（见 `is_h5e_packet`）。
    pub h5e_markers: AtomicU64,
    /// 诊断：队列深度（视频包 / 音频包 / 已解码帧）。
    pub vq: AtomicU64,
    pub aq: AtomicU64,
    pub fq: AtomicU64,
    /// 诊断：累计送入解码线程的包数。
    pub vpkts_in: AtomicU64,
    pub apkts_in: AtomicU64,
    /// 诊断：音频欠载次数（回调没取到足够样本）。
    pub audio_underruns: AtomicU64,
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
            vq: AtomicU64::new(0),
            aq: AtomicU64::new(0),
            fq: AtomicU64::new(0),
            vpkts_in: AtomicU64::new(0),
            apkts_in: AtomicU64::new(0),
            audio_underruns: AtomicU64::new(0),
        }
    }

    fn send(&self, event: PlayerEvent) {
        let _ = self.events.try_send(event);
    }

    fn take_seek(&self) -> Option<f64> {
        self.seek.lock().unwrap().take()
    }
}

/// 会话：持有共享状态，Drop 时置停止位。
struct Session {
    shared: Arc<Shared>,
    /// HLS 前瞻缓存（失败时为 None，demux 直连源站）。
    prefetch: Option<PrefetchSession>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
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
        let (tx, rx) = async_channel::unbounded();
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
                // 音频环形缓冲 4s：解复用节奏跟随视频解码（见下方视频包队列说明），音频
                // 能持续稳定供给；4s 足以吸收 HLS 分片下载抖动，又不会让暂停/seek 反应迟钝。
                let ring = Arc::new(AudioRing::new(4));

                // 音频设备在后台线程建立；失败则降级为无声视频（时钟走系统时间）。
                let audio_rate = audio::start(shared.clone(), ring.clone())
                    .ok()
                    .map(|p| p.sample_rate);
                shared
                    .audio_rate
                    .store(audio_rate.unwrap_or(0), Ordering::Relaxed);

                let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<VideoFrame>(16);
                // 流初始化消息（索引、时基、起始、参数）——解码线程据此创建解码器
                let (video_init_tx, video_init_rx) = std::sync::mpsc::sync_channel::<VideoInit>(1);
                let (audio_init_tx, audio_init_rx) = std::sync::mpsc::sync_channel::<AudioInit>(1);
                // 解包路由队列刻意「浅」：
                // 只有一个解复用线程，视频包队列一旦被网络速度瞬间填满（HLS 能跑到 40x 实时），
                // 解复用就会永久阻塞在视频上，音频包再也读不出来 → 音频主时钟停摆（实测
                // 表现为播放 15s 后彻底卡死、音画不同步）。所以视频队列只留 ~1s（32 包），
                // 让解复用跟着视频解码（约 25 包/秒）的节奏走，音频包就能持续穿过。
                // 音频队列 256 包 ≈ 6s（AAC 1024 样本/包），给分片下载抖动留余量。
                let (video_pkts_tx, video_pkts_rx) =
                    std::sync::mpsc::sync_channel::<ffmpeg::Packet>(32);
                let (audio_pkts_tx, audio_pkts_rx) =
                    std::sync::mpsc::sync_channel::<ffmpeg::Packet>(256);

                let s = shared.clone();
                thread::Builder::new()
                    .name("player-present".into())
                    .spawn(move || present_thread(frame_rx, s))
                    .ok();
                let s = shared.clone();
                let r = ring.clone();
                thread::Builder::new()
                    .name("player-ticker".into())
                    .spawn(move || ticker_thread(s, r))
                    .ok();
                if std::env::var_os("M3U8_TRACE").is_some() {
                    let s = shared.clone();
                    let ring = ring.clone();
                    thread::Builder::new()
                        .name("player-diag".into())
                        .spawn(move || {
                            while !s.stop.load(Ordering::Relaxed) {
                                println!(
                                    "[diag] pos={:5.2}s ring={:5.2}s vq={:3} aq={:3} fq={:2} vin={:5} ain={:5} under={}",
                                    s.clock.position(),
                                    ring.level() as f64
                                        / (s.audio_rate.load(Ordering::Relaxed).max(1) as f64 * 2.0),
                                    s.vq.load(Ordering::Relaxed),
                                    s.aq.load(Ordering::Relaxed),
                                    s.fq.load(Ordering::Relaxed),
                                    s.vpkts_in.load(Ordering::Relaxed),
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
                    .name("player-video-decode".into())
                    .spawn(move || video_decode_thread(video_init_rx, video_pkts_rx, frame_tx, s))
                    .ok();
                let s = shared.clone();
                thread::Builder::new()
                    .name("player-audio-decode".into())
                    .spawn(move || audio_decode_thread(audio_init_rx, audio_pkts_rx, ring, s))
                    .ok();
                let s = shared.clone();
                let origin_url = url;
                thread::Builder::new()
                    .name("player-demux".into())
                    .spawn(move || {
                        demux_thread(
                            demux_url,
                            origin_url,
                            s,
                            video_init_tx,
                            audio_init_tx,
                            video_pkts_tx,
                            audio_pkts_tx,
                        )
                    })
                    .ok();

                if engine.open_gen.load(Ordering::SeqCst) != epoch {
                    shared.stop.store(true, Ordering::Relaxed);
                    return;
                }
                *engine.session.lock().unwrap() = Some(Session { shared, prefetch });
            })
            .ok();
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            let sh = &s.shared;
            sh.paused.store(paused, Ordering::Relaxed);
            // 预缓冲期间时钟由 ticker 负责开播，这里不能把它提前启动
            // （否则开头那段静音会把时钟推快，音画永久错位）。
            if paused || !sh.prebuffering.load(Ordering::Relaxed) {
                sh.clock.set_playing(!paused);
            }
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
        }
    }

    /// 同步播放位置到预取窗口；若音频欠载计数上升则让路。
    pub fn hint_prefetch(&self, pos: f64, underruns: u64) {
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            if let Some(p) = &s.prefetch {
                p.on_playback_stats(pos, underruns);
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

fn demux_thread(
    url: String,
    fallback_url: String,
    shared: Arc<Shared>,
    video_init_tx: SyncSender<VideoInit>,
    audio_init_tx: SyncSender<AudioInit>,
    video_pkts_tx: SyncSender<ffmpeg::Packet>,
    audio_pkts_tx: SyncSender<ffmpeg::Packet>,
) {
    // 限制探测规模：HLS master 有多个变体，默认探测（5s/5MB）会把所有变体
    // 都下载一遍，实测打开要 4–15s。1.5s/2MB 足够拿到音视频参数，打开更快，
    // 也避免未选中的变体抢占带宽（打开后再用 discard 彻底关掉其余变体）。
    let open = |u: &str, shared: &Arc<Shared>| {
        let stop_flag = shared.clone();
        let mut options = ffmpeg::Dictionary::new();
        options.set("analyzeduration", "1500000");
        options.set("probesize", "2000000");
        // 本地 .m3u8 + http://127.0.0.1 分片：默认 whitelist 只有 file,crypto,data，
        // 会报 Protocol 'http' not on whitelist 并导致 Invalid data。
        options.set(
            "protocol_whitelist",
            "file,http,https,tcp,tls,crypto,data",
        );
        // FFmpeg 7+ HLS：放宽分片扩展名检查（代理 URL 已带 .ts/.mp4 等后缀）。
        options.set("allowed_extensions", "ALL");
        options.set("allowed_segment_extensions", "ALL");
        options.set("extension_picky", "0");
        // 直播：从滑窗末尾倒数第 3 个分片起播（点播有 ENDLIST 时此选项无效）。
        // 比从窗口开头播可明显降低开播延迟。
        options.set("live_start_index", "-3");
        ffmpeg::format::input_with_interrupt_and_dictionary(
            u,
            move || stop_flag.stop.load(Ordering::Relaxed),
            options,
        )
    };

    let mut input = match open(&url, &shared) {
        Ok(i) => i,
        Err(first_err) => {
            // 预取改写 playlist 失败时回退源站，恢复可播（预取会话可继续作废）。
            if url != fallback_url {
                match open(&fallback_url, &shared) {
                    Ok(i) => i,
                    Err(e) => {
                        if !shared.stop.load(Ordering::Relaxed) {
                            shared.send(PlayerEvent::Error(format!(
                                "无法打开播放源：{e}（预取路径亦失败：{first_err}）"
                            )));
                        }
                        return;
                    }
                }
            } else {
                if !shared.stop.load(Ordering::Relaxed) {
                    shared.send(PlayerEvent::Error(format!("无法打开播放源：{first_err}")));
                }
                return;
            }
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

    // 时钟：有音频用音频主时钟，否则系统时钟
    if has_audio {
        shared.clock.set_audio_rate(shared.audio_rate.load(Ordering::Relaxed));
    }
    shared.clock.reset(0.0);
    // 有音频时先进入预缓冲：时钟不动、声卡不消耗，等攒够 0.5s 音频再由
    // 位置上报线程开播（否则开头的静音段会让时钟先跑，音画永久错位）。
    shared
        .prebuffering
        .store(true, Ordering::Relaxed);
    shared.clock.set_playing(false);

    // 通知解码线程建立解码器
    if let Some(init) = vinfo {
        if video_init_tx.send(init).is_err() {
            return;
        }
    }
    if let Some(init) = ainfo {
        if audio_init_tx.send(init).is_err() {
            return;
        }
    }

    let duration = {
        let d = input.duration();
        (d > 0).then(|| d as f64 / 1_000_000.0)
    };
    shared.stream_ready.store(true, Ordering::Relaxed);
    shared.send(PlayerEvent::Opened {
        duration,
        has_video,
    });

    // 解复用主循环：只做路由。视频包队列很浅（~1s），因此解复用基本跟着视频
    // 解码的节奏走，音频包能持续穿过；万一视频侧卡住超过 1s，宁可丢一个视频包
    // 也不能让音频断供（音频断供 = 主时钟停摆 = 全链路死锁，实测真流可复现）。
    let trace = std::env::var_os("M3U8_TRACE").is_some();
    let mut n = 0u64;
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        if shared.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(8));
            continue;
        }
        if let Some(secs) = shared.take_seek() {
            do_seek(&mut input, secs, &shared);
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
                "[demux] 读包耗时 {read_ms}ms（包 #{n}, 已读 {} 帧内容？）",
                shared.clock.position()
            );
        }
        n += 1;
        let idx = stream.index();
        if Some(idx) == vindex {
            // 视频包：队列满时短暂等待（浅队列，基本不会等）；超过 1s 由
            // send_video_packet 的安全阀丢弃，保证音频永远有供给。
            let t1 = std::time::Instant::now();
            send_video_packet(&video_pkts_tx, packet, &shared);
            if trace && t1.elapsed().as_millis() > 200 {
                eprintln!(
                    "[demux] 视频队列阻塞 {}ms（pos={:.2}s）",
                    t1.elapsed().as_millis(),
                    shared.clock.position()
                );
            }
        } else if Some(idx) == aindex {
            // 音频是主时钟：满则短暂等待（环形缓冲背压），绝不丢弃
            let t1 = std::time::Instant::now();
            send_audio_packet(&audio_pkts_tx, packet, &shared);
            if trace && t1.elapsed().as_millis() > 200 {
                eprintln!(
                    "[demux] 音频队列阻塞 {}ms（pos={:.2}s）",
                    t1.elapsed().as_millis(),
                    shared.clock.position()
                );
            }
        }
        // 其余流忽略
    }

    if !shared.stop.load(Ordering::Relaxed) {
        shared.clock.set_playing(false);
        shared.send(PlayerEvent::Ended);
    }
}

/// 把视频包送入解码线程（不丢包；仅在 seek/停止时放弃当前包）。
///
/// 与音频同理：视频解码线程独立，阻塞解复用不会直接饿死音频；队列深度按秒设计
/// （512 包 ≈ 20s），因此正常情况下几乎不会阻塞。
fn send_video_packet(
    tx: &SyncSender<ffmpeg::Packet>,
    mut packet: ffmpeg::Packet,
    shared: &Shared,
) {
    let start = std::time::Instant::now();
    loop {
        if shared.stop.load(Ordering::Relaxed) || shared.seeking.load(Ordering::Relaxed) {
            shared.vpkts_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if shared.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        match tx.try_send(packet) {
            Ok(()) => {
                shared.vq.fetch_add(1, Ordering::Relaxed);
                shared.vpkts_in.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(TrySendError::Full(p)) => {
                packet = p;
                // 安全阀：阻塞超过 1s 说明时钟/展示已经停住（缓冲枯竭）。
                // 宁可丢一个视频包，也不能让音频饿死（那会造成永久死锁）。
                if start.elapsed() > Duration::from_secs(1) {
                    shared.vpkts_dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// 把音频包送入音频解码线程（主时钟，绝不丢）。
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
            thread::sleep(Duration::from_millis(4));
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
                thread::sleep(Duration::from_millis(4));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// 视频解码线程：独立于解复用，可安全阻塞（不会饿死音频）。
fn video_decode_thread(
    init_rx: Receiver<VideoInit>,
    pkts_rx: Receiver<ffmpeg::Packet>,
    frame_tx: SyncSender<VideoFrame>,
    shared: Arc<Shared>,
) {
    let Ok((_index, tb, start, parameters)) = init_rx.recv() else {
        return;
    };
    let Some(decoder) = ffmpeg::codec::context::Context::from_parameters(parameters)
        .ok()
        .and_then(|ctx| ctx.decoder().video().ok())
    else {
        eprintln!("无法创建视频解码器");
        return;
    };
    let mut pipe = VideoPipeline::new(tb, start, decoder);
    let mut last_epoch = shared.seek_gen.load(Ordering::Relaxed);

    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let epoch = shared.seek_gen.load(Ordering::Relaxed);
        if epoch != last_epoch {
            last_epoch = epoch;
            pipe.flush_decoder();
            pipe.last_pts = 0.0;
            while pkts_rx.try_recv().is_ok() {}
            continue;
        }
        match pkts_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(packet) => {
                pipe.decode(&packet, &shared, &frame_tx, last_epoch);
                shared.vq.fetch_sub(1, Ordering::Relaxed);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    pipe.flush(&shared, &frame_tx, last_epoch);
}

/// 音频解码线程：主时钟来源，环形缓冲被 cpal 排空。
fn audio_decode_thread(
    init_rx: Receiver<AudioInit>,
    pkts_rx: Receiver<ffmpeg::Packet>,
    ring: Arc<AudioRing>,
    shared: Arc<Shared>,
) {
    let Ok((_index, _tb, _start, parameters)) = init_rx.recv() else {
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
    let mut pipe = AudioPipeline::new(decoder, rate, ring.clone());
    let mut last_epoch = shared.seek_gen.load(Ordering::Relaxed);

    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let epoch = shared.seek_gen.load(Ordering::Relaxed);
        if epoch != last_epoch {
            last_epoch = epoch;
            pipe.flush_decoder();
            ring.clear();
            while pkts_rx.try_recv().is_ok() {}
            continue;
        }
        match pkts_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(packet) => {
                pipe.decode(&packet, &shared);
                shared.aq.fetch_sub(1, Ordering::Relaxed);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    pipe.flush(&shared);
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
    *shared.latest.lock().unwrap() = None;
    shared.seeking.store(false, Ordering::Relaxed);
    shared.clock.reset(secs);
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

    fn decode(
        &mut self,
        packet: &ffmpeg::Packet,
        shared: &Shared,
        video_tx: &SyncSender<VideoFrame>,
        epoch: u64,
    ) {
        // 央视 h5e 加密流检测：视频 NAL type 25 且首字节 1 即加密标记。
        // 这种流用任何标准解码器都只会「花屏」，明确报错比让用户看马赛克好。
        if self.h5e_scanned < 400 {
            self.h5e_scanned += 1;
            if is_h5e_packet(packet) && shared.h5e_markers.fetch_add(1, Ordering::Relaxed) >= 2 {
                shared.send(PlayerEvent::Error(
                    "该视频是央视 h5e 加密流，标准解码器只会出现花屏（不是本程序故障）。\
                     请在央视网页面观看；若需本地播放，请换用未加密的 m3u8 链接。"
                        .into(),
                ));
                shared.stop.store(true, Ordering::Relaxed);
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
            self.emit(frame, shared, video_tx, epoch);
        }
    }

    fn emit(
        &mut self,
        frame: VideoRaw,
        shared: &Shared,
        video_tx: &SyncSender<VideoFrame>,
        epoch: u64,
    ) {
        // seek 已发生：丢弃本包解出的旧帧，避免污染 seek 后的首帧对齐与预缓冲条件。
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
        // 首帧时间线对齐：直播流的 pts 常是绝对值（例如 24893s），也可能首个
        // 关键帧来得很慢。无论哪种情况，首帧都应该「现在就播」，否则播放线程会
        // 一直等一个几小时后的 pts，解码器塞满 → 整条管线卡死（实测直播 0 帧）。
        // seek 后同理：FFmpeg 常落到目标前的关键帧，原始 PTS 落后时钟；必须把
        // 时间线平移到当前时钟，否则展示线程会把整段新帧当过期丢掉（有声无画）。
        let mut pts = pts;
        let clock = shared.clock.position();
        if shared.vframes_decoded.load(Ordering::Relaxed) == 0 {
            if (pts - clock).abs() > 0.25 {
                self.norm.shift(clock - pts);
                pts = clock;
            }
        } else if shared.clock.playing() && pts < clock - 3.0 {
            // 兜底：时间线意外落后时钟（直播时间戳跳变等）→ 平移到当前时刻，
            // 避免整段画面被当作过期帧丢弃后永久黑屏。
            self.norm.shift(clock - pts);
            pts = clock;
        }
        self.last_pts = pts;

        if self.scaler.is_none() || self.src_w != w || self.src_h != h {
            if !self.rebuild(w, h) {
                return;
            }
        }
        if let Err(e) = self.scaler.as_mut().unwrap().run(&frame, &mut self.out) {
            if matches!(e, ffmpeg::Error::InputChanged) {
                if !self.rebuild(w, h) {
                    return;
                }
                if self.scaler.as_mut().unwrap().run(&frame, &mut self.out).is_err() {
                    return;
                }
            } else {
                return;
            }
        }

        let stride = self.out.stride(0);
        let data0 = self.out.data(0);
        let row_bytes = self.dst_w as usize * 4;
        let mut data = Vec::with_capacity(row_bytes * self.dst_h as usize);
        for y in 0..self.dst_h as usize {
            let start = y * stride;
            let end = start + row_bytes;
            if end > data0.len() {
                return;
            }
            data.extend_from_slice(&data0[start..end]);
        }

        if send_video(
            video_tx,
            VideoFrame {
                data,
                width: self.dst_w,
                height: self.dst_h,
                pts,
            },
            shared,
            epoch,
        ) {
            shared.vframes_decoded.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn rebuild(&mut self, w: u32, h: u32) -> bool {
        let (dw, dh) = fit_size(w, h);
        let scaler = match Scaler::get(self.decoder.format(), w, h, Pixel::BGRA, dw, dh, Flags::BILINEAR)
        {
            Ok(s) => s,
            Err(_) => return false,
        };
        self.scaler = Some(scaler);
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

    fn flush(&mut self, shared: &Shared, video_tx: &SyncSender<VideoFrame>, epoch: u64) {
        if self.decoder.send_eof().is_err() {
            return;
        }
        loop {
            let mut frame = VideoRaw::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            self.emit(frame, shared, video_tx, epoch);
        }
    }
}

/// 音频管线：解码 + 重采样为立体声 f32 + 压入环形缓冲。
struct AudioPipeline {
    decoder: ffmpeg::decoder::Audio,
    resampler: Option<Resampler>,
    src_fmt: Sample,
    src_layout: ChannelLayout,
    src_rate: u32,
    dst_rate: u32,
    ring: Arc<AudioRing>,
}

impl AudioPipeline {
    fn new(
        decoder: ffmpeg::decoder::Audio,
        dst_rate: u32,
        ring: Arc<AudioRing>,
    ) -> Self {
        Self {
            decoder,
            resampler: None,
            src_fmt: Sample::None,
            src_layout: ChannelLayout::STEREO,
            src_rate: 0,
            dst_rate,
            ring,
        }
    }

    fn decode(&mut self, packet: &ffmpeg::Packet, shared: &Shared) {
        if self.decoder.send_packet(packet).is_err() {
            return;
        }
        loop {
            let mut frame = AudioFrame::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            self.emit(&frame, shared);
        }
    }

    fn emit(&mut self, frame: &AudioFrame, shared: &Shared) {
        if !self.ensure_resampler(frame) {
            return;
        }
        // 输出缓冲必须按目标采样率放大后再交给重采样器。
        //
        // ffmpeg-next 的 `Resampler::run` 只在输出帧「为空」时才分配缓冲，且按
        // **输入**样本数分配；22050Hz 的流上调到 48000Hz 时每包应产出 2229 帧，
        // 却只能写出 1024 帧（其余被截断丢弃）。结果是音频以 2.18 倍速被声卡抽走，
        // 环形缓冲永远补不满 —— 真机上表现为持续卡顿、音画不同步。
        let src_n = frame.samples();
        if src_n == 0 {
            return;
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
        push_audio(&self.ring, data, shared);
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

    fn flush(&mut self, shared: &Shared) {
        if self.decoder.send_eof().is_err() {
            return;
        }
        loop {
            let mut frame = AudioFrame::empty();
            if self.decoder.receive_frame(&mut frame).is_err() {
                break;
            }
            self.emit(&frame, shared);
        }
    }
}

/// 把一帧视频送入节流通道（仅视频解码线程调用，可安全阻塞）。
/// 暂停时等待，seek/停止/纪元变化时丢弃；满则短等展示线程排空。
fn send_video(
    tx: &SyncSender<VideoFrame>,
    mut frame: VideoFrame,
    shared: &Shared,
    epoch: u64,
) -> bool {
    loop {
        if shared.stop.load(Ordering::Relaxed)
            || shared.seeking.load(Ordering::Relaxed)
            || shared.seek_gen.load(Ordering::Relaxed) != epoch
        {
            return false;
        }
        if shared.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        match tx.try_send(frame) {
            Ok(()) => {
                shared.fq.fetch_add(1, Ordering::Relaxed);
                return true;
            }
            Err(TrySendError::Full(f)) => {
                frame = f;
                thread::sleep(Duration::from_millis(4));
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
}

/// 把重采样样本压入环形缓冲（背压：满则等待；seek/停止中断）。
fn push_audio(ring: &AudioRing, data: &[f32], shared: &Shared) {
    let mut pushed = 0usize;
    while pushed < data.len() {
        if shared.stop.load(Ordering::Relaxed) || shared.seeking.load(Ordering::Relaxed) {
            return;
        }
        if shared.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        let n = ring.push_some(&data[pushed..]);
        pushed += n;
        if n > 0 {
            shared
                .audio_samples
                .fetch_add(n as u64, Ordering::Relaxed);
        }
        if pushed < data.len() {
            thread::sleep(Duration::from_millis(4));
        }
    }
}

/// 展示线程：按主时钟节拍发布最新帧。
fn present_thread(rx: Receiver<VideoFrame>, shared: Arc<Shared>) {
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
            while rx.try_recv().is_ok() {}
            continue;
        }
        if shared.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(8));
            continue;
        }

        let frame = match rx.recv_timeout(Duration::from_millis(60)) {
            Ok(f) => {
                shared.fq.fetch_sub(1, Ordering::Relaxed);
                f
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if shared.seek_gen.load(Ordering::Relaxed) != last_epoch {
            continue;
        }

        // 等待到播放时刻（允许 10ms 提前）。主时钟由声卡实时推进；预缓冲/暂停期间
        // 时钟不动，视频一起等待，等开播后严格按 PTS 播放，保证音画同步。
        loop {
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            if shared.paused.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(8));
                continue;
            }
            if shared.seek_gen.load(Ordering::Relaxed) != last_epoch {
                break;
            }
            let delta = frame.pts - shared.clock.position();
            if delta <= 0.010 {
                break;
            }
            let ms = (delta * 1000.0) as u64;
            thread::sleep(Duration::from_millis(ms.clamp(2, 20)));
        }
        if shared.seek_gen.load(Ordering::Relaxed) != last_epoch {
            continue;
        }
        // 已严重落后（>0.5s）：丢弃，避免积压帧逐个「快进」追赶
        if frame.pts - shared.clock.position() < -0.5 {
            continue;
        }

        let frame_pts = frame.pts;
        if frame_pts <= last_pts {
            shared.vframes_dup_pts.fetch_add(1, Ordering::Relaxed);
        }
        last_pts = frame_pts;
        *shared.latest.lock().unwrap() = Some(frame);
        shared.vframes_presented.fetch_add(1, Ordering::Relaxed);
        shared.send(PlayerEvent::FrameReady);
    }
}

/// 位置上报线程（同时负责结束预缓冲）。
fn ticker_thread(shared: Arc<Shared>, ring: Arc<AudioRing>) {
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
                // 开播条件：音频攒够 0.5s（或没有音频）且首个视频帧已解码（或没有
                // 视频）。这样音画从同一时刻起播；3s 超时兜底，避免异常流永远等待。
                let audio_ok = !has_audio || ring.level() >= prebuffer_samples;
                let video_ok = !shared.has_video.load(Ordering::Relaxed)
                    || shared.vframes_decoded.load(Ordering::Relaxed) > 0;
                if (audio_ok && video_ok) || prebuffer_ms >= 3000 {
                    shared.prebuffering.store(false, Ordering::Relaxed);
                    if !shared.paused.load(Ordering::Relaxed) {
                        shared.clock.set_playing(true);
                    }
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

/// 缩放目标尺寸：最长边不超过 1280，保持纵横比，宽高取偶数。
fn fit_size(w: u32, h: u32) -> (u32, u32) {
    const MAX: u32 = 1280;
    let (mut w, mut h) = (w.max(2), h.max(2));
    let longest = w.max(h);
    if longest > MAX {
        let scale = MAX as f64 / longest as f64;
        w = (w as f64 * scale) as u32;
        h = (h as f64 * scale) as u32;
    }
    ((w & !1).max(2), (h & !1).max(2))
}

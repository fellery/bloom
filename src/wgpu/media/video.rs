//! Video playback: a decode thread feeding frames to the UI thread.
//!
//! Decoding runs on its own thread and communicates over channels, so a slow
//! decode never blocks the UI. Commands go one way, decoded frames the other.
//!
//! AvClock is the timebase. It stores an anchor presentation timestamp plus
//! the instant that anchor was set, so the current position is a subtraction
//! rather than an accumulator that drifts. Pausing folds elapsed time back
//! into the anchor.
//!
//! Seeks carry an epoch number. Frames decoded before a seek are still in
//! flight when it lands, so anything tagged with an older epoch is discarded
//! rather than displayed.
//!
//! Positions are measured from the container's start_time, not from zero.
//! Transport streams and MPEG program streams routinely start at 1.4s or far
//! later, while the probed duration, the scrub bar and trim all count from
//! zero; reporting raw timestamps made a .ts stop that much early and seek
//! that much off. stream_origin is subtracted from every decoded timestamp
//! and added back to every seek.
//!
//! A precise seek must land at or before its target, then decode forward. Most
//! containers do; MPEG-TS has no index, and its timestamp bisection lands on
//! the keyframe after the target, so a precise seek to 2s showed 2.5s. When the
//! first frame decoded after a precise seek is already past the target, the
//! seek is repeated from further back, doubling the lead up to MAX_SEEK_LEAD.
//! The retry keeps the seek's epoch, because the UI is still waiting on it.
//!
//! frame_interval is the clip's real frame spacing, used to step and to find
//! the last frame; tick_interval is how often the UI polls, clamped to 24..120
//! fps. They were one clamped value, so on a clip below 24 fps a step back
//! landed on the same frame and seeking to the last frame found none.
//!
//! A packet or frame that fails to decode, convert or resample is skipped, as
//! ffmpeg's own tools do; returning the error ended the decode thread, and one
//! bad packet in a transport stream capture froze playback for good. Anything
//! that still ends the thread drops its frame sender, and the player treats
//! that disconnect as end of stream, so a seek sent to a dead thread ends
//! playback instead of leaving it waiting.
//!
//! Opening waits for the first frame on the UI thread, so it also watches eos:
//! a stream that reaches end of file without producing a frame would otherwise
//! leave the decode thread waiting for a command and the UI waiting for a
//! frame. The scaler is built from each decoded frame rather than from the
//! stream's parameters, because a stream that never decodes has no pixel
//! format, and swscale aborts the process when asked to convert from none. A
//! frame whose size or format differs from the last one rebuilds it, and every
//! frame is scaled to the size the video opened at.
//!
//! Playback speed scales the clock. With audio, the decode thread runs the
//! resampled sound through ffmpeg's atempo filter, which changes its tempo
//! without changing its pitch, and the audio clock counts each played sample
//! as speed samples of the stream. Changing the speed re-seeks to the current
//! position: the ring still holds sound stretched for the old speed, and the
//! seek is what empties it and rebuilds the filter for the new one. If the
//! filter cannot be built the sound is dropped rather than played at the
//! wrong speed, and the clock runs on wall time alone.

use std::collections::VecDeque;
use std::io::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use ffmpeg::format::Pixel;
use ffmpeg::format::Sample;
use ffmpeg::format::sample::Type as SampleType;
use ffmpeg::software::resampling::Context as Resampler;
use ffmpeg::software::scaling::{Context as Scaler, Flags};
use ffmpeg_next as ffmpeg;
use image::ImageError;
use ringbuf::traits::Producer;

use super::audio::{AudioOutput, AudioParams};
use super::image_data::ImageData;

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv",
];

pub const VIDEO_SCRUB_STEPS: usize = 1000;

const MIB: usize = 1024 * 1024;

/// How many whole RGBA frames of this size fit in `budget`, within [min, max].
/// Every queue of decoded frames is sized this way: a count alone lets 4K and
/// 8K video hold gigabytes.
fn frames_within(budget: usize, width: u32, height: u32, min: usize, max: usize) -> usize {
    let frame_bytes = (width as usize * height as usize * 4).max(1);
    (budget / frame_bytes).clamp(min, max)
}

/// Decoded frames waiting in the channel for the UI.
fn frame_buffer_len(width: u32, height: u32) -> usize {
    frames_within(384 * MIB, width, height, 4, 48)
}

/// Frames the decoder holds back while the channel is full, so it can keep
/// reading audio.
fn pending_len(width: u32, height: u32) -> usize {
    frames_within(256 * MIB, width, height, 4, 24)
}

/// Frames the UI keeps for stepping backward.
fn history_len(width: u32, height: u32) -> usize {
    frames_within(256 * MIB, width, height, 4, 16)
}

fn err(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> ImageError {
    ImageError::IoError(Error::other(e))
}

#[derive(Debug, Clone)]
pub struct VideoInfo {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    pub avg_fps: f64,
    pub frame_count: u64,
    pub has_audio: bool,
    pub rotation: u8,
    pub meta: VideoMeta,
}

#[derive(Debug, Clone, Default)]
pub struct VideoMeta {
    pub codec: Option<String>,
    pub bitrate: Option<String>,
    pub pixel_format: Option<String>,
    pub bit_depth: Option<String>,
    pub color_space: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_sample_rate: Option<String>,
    pub audio_channels: Option<String>,
    pub audio_bitrate: Option<String>,
}

struct VideoFrame {
    data: Arc<ImageData>,
    pts: Duration,
    epoch: u64,
}

enum VideoCommand {
    Stop,
    Seek { target: Duration, precise: bool },
}

struct AvClock {
    anchor_pts: Duration,
    anchor_instant: Instant,
    paused: bool,
    speed: f64,
}

impl AvClock {
    fn new() -> Self {
        Self {
            anchor_pts: Duration::ZERO,
            anchor_instant: Instant::now(),
            paused: true,
            speed: 1.0,
        }
    }

    fn now(&self) -> Duration {
        if self.paused {
            self.anchor_pts
        } else {
            self.anchor_pts + self.anchor_instant.elapsed().mul_f64(self.speed)
        }
    }

    fn set_speed(&mut self, speed: f64) {
        self.anchor_pts = self.now();
        self.anchor_instant = Instant::now();
        self.speed = speed;
    }

    fn pause(&mut self) {
        self.anchor_pts = self.now();
        self.paused = true;
    }

    fn resume(&mut self) {
        self.anchor_instant = Instant::now();
        self.paused = false;
    }

    fn reset(&mut self, to: Duration) {
        self.anchor_pts = to;
        self.anchor_instant = Instant::now();
    }
}

pub struct VideoState {
    info: VideoInfo,
    pub current: Arc<ImageData>,
    frame_rx: Receiver<VideoFrame>,
    cmd_tx: Sender<VideoCommand>,
    decode_thread: Option<JoinHandle<()>>,
    audio: Option<AudioOutput>,
    clock: AvClock,
    eos: Arc<AtomicBool>,
    frames: VecDeque<(Arc<ImageData>, Duration)>,
    cursor: usize,
    position: Duration,
    expected_epoch: u64,
    awaiting_seek: bool,
    stepped: bool,
    ended: bool,
    stall_clock: Option<Duration>,
    decoder_gone: bool,
    speed: f32,
}

impl VideoState {
    pub fn new(info: VideoInfo) -> Result<Self, ImageError> {
        let (frame_tx, frame_rx) =
            crossbeam_channel::bounded(frame_buffer_len(info.width, info.height));
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();

        let (audio, audio_params) = match info.has_audio.then(AudioOutput::new) {
            Some(Ok((output, params))) => (Some(output), Some(params)),
            Some(Err(e)) => {
                eprintln!("audio init failed, playing silent: {e}");
                (None, None)
            }
            None => (None, None),
        };

        let eos = Arc::new(AtomicBool::new(false));
        let thread_info = info.clone();
        let thread_eos = Arc::clone(&eos);
        let decode_thread = std::thread::spawn(move || {
            decode_loop(thread_info, frame_tx, cmd_rx, audio_params, thread_eos)
        });

        let first = first_frame(&frame_rx, &eos)?;
        let position = first.pts;
        let current = Arc::clone(&first.data);

        if let Some(audio) = &audio {
            audio.set_base(position);
        }

        Ok(Self {
            info,
            current,
            frame_rx,
            cmd_tx,
            decode_thread: Some(decode_thread),
            audio,
            clock: AvClock::new(),
            eos,
            frames: VecDeque::from([(Arc::clone(&first.data), first.pts)]),
            cursor: 0,
            position,
            expected_epoch: 0,
            awaiting_seek: false,
            stepped: false,
            ended: false,
            stall_clock: None,
            decoder_gone: false,
            speed: 1.0,
        })
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    #[cfg(test)]
    pub(crate) fn current_pixels(&self) -> Arc<Vec<u8>> {
        self.current.pixels_snapshot()
    }

    pub fn duration(&self) -> Duration {
        self.info.duration
    }

    pub fn rotation(&self) -> u8 {
        self.info.rotation
    }

    pub fn meta(&self) -> &VideoMeta {
        &self.info.meta
    }

    pub fn avg_fps(&self) -> f64 {
        self.info.avg_fps
    }

    pub fn frame_count(&self) -> u64 {
        self.info.frame_count
    }

    pub fn position(&self) -> Duration {
        self.position
    }

    fn master_now(&self) -> Duration {
        match &self.audio {
            Some(audio) => audio.position(),
            None => self.clock.now(),
        }
    }

    pub fn play(&mut self) {
        if self.audio.is_some() {
            let dropped = self.audio.as_ref().is_some_and(|a| a.take_dropped());
            if self.stepped || dropped {
                self.stepped = false;
                self.seek(self.position, true);
            }
            if let Some(audio) = &self.audio {
                audio.play();
            }
        } else {
            self.clock.reset(self.position);
            self.clock.resume();
        }
    }

    pub fn pause(&mut self) {
        match &self.audio {
            Some(audio) => audio.pause(),
            None => self.clock.pause(),
        }
    }

    fn recv_next(&mut self) -> Option<VideoFrame> {
        loop {
            match self.frame_rx.try_recv() {
                Ok(f) if f.epoch != self.expected_epoch => continue,
                Ok(f) => return Some(f),
                Err(TryRecvError::Disconnected) => {
                    self.decoder_gone = true;
                    return None;
                }
                Err(TryRecvError::Empty) => return None,
            }
        }
    }

    fn stream_over(&self) -> bool {
        self.decoder_gone || self.eos.load(Ordering::Acquire)
    }

    fn recv_until(&mut self, dur: Duration) -> Option<VideoFrame> {
        let deadline = Instant::now() + dur;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match self.frame_rx.recv_timeout(remaining) {
                Ok(f) if f.epoch != self.expected_epoch => continue,
                Ok(f) => return Some(f),
                Err(_) => return None,
            }
        }
    }

    fn push_frame(&mut self, f: VideoFrame) {
        self.frames.push_back((f.data, f.pts));
        if self.frames.len() > history_len(self.info.width, self.info.height) {
            self.frames.pop_front();
            self.cursor = self.cursor.saturating_sub(1);
        }
    }

    fn show_cursor(&mut self) -> Option<Arc<ImageData>> {
        let (img, pts) = self.frames.get(self.cursor)?;
        self.position = *pts;
        self.current = Arc::clone(img);
        Some(Arc::clone(img))
    }

    fn land_into_window(&mut self, dur: Duration) -> bool {
        match self.recv_until(dur) {
            Some(f) => {
                self.realign(f.pts);
                self.push_frame(f);
                self.cursor = self.frames.len() - 1;
                self.awaiting_seek = false;
                true
            }
            None => false,
        }
    }

    pub fn step(&mut self, forward: bool) -> Option<Arc<ImageData>> {
        self.pause();

        if self.awaiting_seek && !self.land_into_window(Duration::from_millis(200)) {
            return None;
        }

        if forward {
            if self.cursor + 1 < self.frames.len() {
                self.cursor += 1;
            } else {
                let f = self.recv_until(Duration::from_millis(150))?;
                self.push_frame(f);
                self.cursor = self.frames.len() - 1;
            }
        } else if self.cursor > 0 {
            self.cursor -= 1;
        } else {
            let back = self.frame_interval().mul_f64(1.5);
            let target = self.position.saturating_sub(back);
            self.seek(target, true);
            if !self.land_into_window(Duration::from_millis(250)) {
                return None;
            }
        }

        if self.audio.is_some() {
            self.stepped = true;
        }
        self.show_cursor()
    }

    pub fn is_ended(&self) -> bool {
        self.ended
    }

    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn set_volume(&self, volume: f32) {
        if let Some(audio) = &self.audio {
            audio.set_volume(volume);
        }
    }

    pub fn set_speed(&mut self, speed: f32) {
        if speed == self.speed {
            return;
        }
        self.speed = speed;
        match &self.audio {
            Some(audio) => {
                audio.set_speed(speed);
                self.seek(self.position, true);
            }
            None => self.clock.set_speed(speed as f64),
        }
    }

    pub fn is_seeking(&self) -> bool {
        self.awaiting_seek
    }

    pub fn frame_interval(&self) -> Duration {
        let fps = if self.info.avg_fps > 0.1 {
            self.info.avg_fps.min(1000.0)
        } else {
            30.0
        };
        Duration::from_secs_f64(1.0 / fps)
    }

    pub fn tick_interval(&self) -> Duration {
        let fps = if self.info.avg_fps > 1.0 {
            (self.info.avg_fps * self.speed as f64).clamp(24.0, 120.0)
        } else {
            60.0
        };
        Duration::from_secs_f64(1.0 / fps)
    }

    pub fn seek_target_from_step(&self, step: usize) -> Duration {
        let steps = VIDEO_SCRUB_STEPS.max(2);
        let frac = (step as f64 / (steps - 1) as f64).clamp(0.0, 1.0);
        self.info.duration.mul_f64(frac)
    }

    pub fn seek(&mut self, target: Duration, precise: bool) {
        let target = target.min(self.info.duration);
        self.expected_epoch += 1;
        self.ended = false;
        self.stall_clock = None;
        self.awaiting_seek = true;
        self.stepped = false;
        self.position = target;
        self.frames.clear();
        self.cursor = 0;
        self.eos.store(false, Ordering::Relaxed);
        match &self.audio {
            Some(audio) => audio.seek_reset(target),
            None => self.clock.reset(target),
        }
        let _ = self.cmd_tx.send(VideoCommand::Seek { target, precise });
    }

    fn realign(&mut self, pts: Duration) {
        match &self.audio {
            Some(audio) => audio.set_base(pts),
            None => self.clock.reset(pts),
        }
    }

    fn poll_ended(&mut self) {
        if self.decoder_gone {
            self.ended = true;
            return;
        }
        if !self.eos.load(Ordering::Relaxed) {
            return;
        }
        let now = self.master_now();
        if now + self.frame_interval() >= self.info.duration {
            self.ended = true;
            return;
        }
        if self.stall_clock == Some(now) {
            self.ended = true;
        } else {
            self.stall_clock = Some(now);
        }
    }

    pub fn present(&mut self) -> Option<Arc<ImageData>> {
        if self.awaiting_seek {
            if self.frames.is_empty() {
                match self.recv_next() {
                    Some(f) => self.push_frame(f),
                    None => {
                        if self.stream_over() {
                            self.awaiting_seek = false;
                            self.ended = true;
                        }
                        return None;
                    }
                }
            }
            self.awaiting_seek = false;
            self.cursor = self.frames.len() - 1;
            self.realign(self.frames[self.cursor].1);
            return self.show_cursor();
        }

        let now = self.master_now();
        let mut advanced = false;
        loop {
            if self.cursor + 1 < self.frames.len() {
                if self.frames[self.cursor + 1].1 <= now {
                    self.cursor += 1;
                    advanced = true;
                    continue;
                }
                break;
            }
            match self.recv_next() {
                Some(f) => {
                    let future = f.pts > now;
                    self.push_frame(f);
                    if future {
                        break;
                    }
                    self.cursor = self.frames.len() - 1;
                    advanced = true;
                }
                None => {
                    self.poll_ended();
                    break;
                }
            }
        }

        if advanced { self.show_cursor() } else { None }
    }
}

fn first_frame(
    frame_rx: &Receiver<VideoFrame>,
    eos: &AtomicBool,
) -> Result<VideoFrame, ImageError> {
    use crossbeam_channel::RecvTimeoutError;
    loop {
        match frame_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(f) => return Ok(f),
            Err(RecvTimeoutError::Timeout) if eos.load(Ordering::Acquire) => {
                return frame_rx
                    .try_recv()
                    .map_err(|_| err("no decodable video frame"));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(err("no decodable video frame")),
        }
    }
}

impl Drop for VideoState {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(VideoCommand::Stop);
        if let Some(handle) = self.decode_thread.take() {
            let _ = handle.join();
        }
    }
}

fn init_ffmpeg() -> Result<(), ImageError> {
    ffmpeg::init().map_err(err)?;
    ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Fatal);
    Ok(())
}

/// The size to show a video at: its stored size stretched by the sample aspect
/// ratio, so anamorphic video (DVD, HDV) has square pixels. A ratio above 1
/// widens the frame and one below 1 makes it taller, so no stored pixel is lost.
/// A ratio past MAX_SAR is a corrupt header, and would make frames too large to hold.
pub(crate) fn display_size(
    stream: &ffmpeg::format::stream::Stream,
    decoder: &ffmpeg::decoder::Video,
) -> (u32, u32) {
    let (w, h) = (decoder.width(), decoder.height());
    // SAFETY: the stream pointer is valid for the stream's lifetime.
    let from_stream = unsafe { (*stream.as_ptr()).sample_aspect_ratio };
    let sar = if from_stream.num > 0 && from_stream.den > 0 {
        from_stream.num as f64 / from_stream.den as f64
    } else {
        let r = decoder.aspect_ratio();
        if r.numerator() > 0 && r.denominator() > 0 {
            r.numerator() as f64 / r.denominator() as f64
        } else {
            1.0
        }
    };
    stretch(w, h, sar)
}

/// Real anamorphic formats stay within about 2.4 either way.
const MAX_SAR: f64 = 4.0;

fn stretch(w: u32, h: u32, sar: f64) -> (u32, u32) {
    let plausible = (1.0 / MAX_SAR..=MAX_SAR).contains(&sar);
    if !plausible || (sar - 1.0).abs() < 1e-3 || w == 0 || h == 0 {
        (w, h)
    } else if sar > 1.0 {
        ((w as f64 * sar).round() as u32, h)
    } else {
        (w, (h as f64 / sar).round() as u32)
    }
}

pub fn probe_video(path: &Path) -> Result<VideoInfo, ImageError> {
    init_ffmpeg()?;
    let ictx = ffmpeg::format::input(path).map_err(err)?;

    let stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| err("no video stream"))?;

    let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .map_err(err)?
        .decoder()
        .video()
        .map_err(err)?;

    let avg = stream.avg_frame_rate();
    let avg_fps = if avg.denominator() != 0 {
        avg.numerator() as f64 / avg.denominator() as f64
    } else {
        0.0
    };

    let tb = stream.time_base();
    let duration = if stream.duration() > 0 && tb.denominator() != 0 {
        let secs = stream.duration() as f64 * tb.numerator() as f64 / tb.denominator() as f64;
        Duration::from_secs_f64(secs)
    } else {
        Duration::from_micros(ictx.duration().max(0) as u64)
    };
    let audio_stream = ictx.streams().best(ffmpeg::media::Type::Audio);
    let has_audio = audio_stream.is_some();
    let rotation = stream_rotation(&stream);

    let video_params = stream.parameters();
    let mut meta = VideoMeta {
        codec: codec_label(&video_params),
        bitrate: param_bitrate(&video_params),
        pixel_format: decoder.format().descriptor().map(|d| d.name().to_string()),
        bit_depth: component_depth(decoder.format()).map(|b| format!("{b}-bit")),
        color_space: decoder.color_space().name().map(str::to_string),
        ..VideoMeta::default()
    };
    if let Some(astream) = audio_stream {
        let params = astream.parameters();
        let codec = codec_label(&params);
        let bitrate = param_bitrate(&params);
        if let Ok(adec) = ffmpeg::codec::context::Context::from_parameters(params)
            .and_then(|c| c.decoder().audio())
        {
            meta.audio_codec = codec;
            meta.audio_sample_rate = Some(format!("{:.1} kHz", adec.rate() as f64 / 1000.0));
            meta.audio_channels = Some(channel_label(adec.channels()));
            meta.audio_bitrate = bitrate;
        }
    }

    let (width, height) = display_size(&stream, &decoder);
    Ok(VideoInfo {
        path: path.to_path_buf(),
        width,
        height,
        duration,
        avg_fps,
        frame_count: stream.frames().max(0) as u64,
        has_audio,
        rotation,
        meta,
    })
}

fn codec_label(params: &ffmpeg::codec::Parameters) -> Option<String> {
    let name = params.id().name();
    if name.is_empty() {
        return None;
    }
    let upper = name.to_uppercase();
    match profile_name(params) {
        Some(p) => Some(format!("{upper} ({p})")),
        None => Some(upper),
    }
}

fn param_bitrate(params: &ffmpeg::codec::Parameters) -> Option<String> {
    let bits = unsafe { (*params.as_ptr()).bit_rate };
    if bits <= 0 {
        return None;
    }
    let mbps = bits as f64 / 1_000_000.0;
    if mbps >= 1.0 {
        Some(format!("{mbps:.1} Mbps"))
    } else {
        Some(format!("{:.0} kbps", bits as f64 / 1000.0))
    }
}

fn component_depth(format: Pixel) -> Option<u32> {
    let descriptor = format.descriptor()?;
    let depth = unsafe { (*descriptor.as_ptr()).comp[0].depth };
    (depth > 0).then_some(depth as u32)
}

fn channel_label(channels: u16) -> String {
    match channels {
        1 => "Mono".to_string(),
        2 => "Stereo".to_string(),
        6 => "5.1".to_string(),
        8 => "7.1".to_string(),
        n => format!("{n} ch"),
    }
}

fn profile_name(params: &ffmpeg::codec::Parameters) -> Option<&'static str> {
    use ffmpeg::codec::id::Id;
    let profile = unsafe { (*params.as_ptr()).profile };
    if profile < 0 {
        return None;
    }
    Some(match (params.id(), profile) {
        (Id::HEVC, 1) => "Main",
        (Id::HEVC, 2) => "Main 10",
        (Id::HEVC, 3) => "Main Still",
        (Id::HEVC, 4) => "Range Ext",
        (Id::H264, 66) => "Baseline",
        (Id::H264, 77) => "Main",
        (Id::H264, 88) => "Extended",
        (Id::H264, 100) => "High",
        (Id::H264, 110) => "High 10",
        (Id::H264, 122) => "High 4:2:2",
        (Id::H264, 244) => "High 4:4:4",
        (Id::AV1, 0) => "Main",
        (Id::AV1, 1) => "High",
        (Id::AV1, 2) => "Professional",
        (Id::VP9, 0) => "Profile 0",
        (Id::VP9, 2) => "Profile 2",
        _ => return None,
    })
}

fn stream_rotation(stream: &ffmpeg::format::stream::Stream) -> u8 {
    use ffmpeg::codec::packet::side_data::Type;
    for sd in stream.side_data() {
        if sd.kind() == Type::DisplayMatrix {
            let bytes = sd.data();
            if bytes.len() >= 36 {
                let m = |i: usize| {
                    i32::from_ne_bytes([
                        bytes[i * 4],
                        bytes[i * 4 + 1],
                        bytes[i * 4 + 2],
                        bytes[i * 4 + 3],
                    ]) as f64
                        / 65536.0
                };
                let quarter = (m(1).atan2(m(0)).to_degrees() / 90.0).round() as i32;
                return quarter.rem_euclid(4) as u8;
            }
        }
    }
    0
}

enum Flow {
    Continue,
    Stop,
    Seek(Duration, bool),
}

const MAX_SEEK_LEAD: Duration = Duration::from_secs(8);

fn drain_pending(frame_tx: &Sender<VideoFrame>, pending: &mut VecDeque<VideoFrame>) -> Flow {
    while let Some(frame) = pending.pop_front() {
        match frame_tx.try_send(frame) {
            Ok(()) => {}
            Err(crossbeam_channel::TrySendError::Full(frame)) => {
                pending.push_front(frame);
                return Flow::Continue;
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => return Flow::Stop,
        }
    }
    Flow::Continue
}

fn send_frame(
    frame_tx: &Sender<VideoFrame>,
    cmd_rx: &Receiver<VideoCommand>,
    pending: &mut VecDeque<VideoFrame>,
    frame: VideoFrame,
    max_pending: usize,
) -> Flow {
    match drain_pending(frame_tx, pending) {
        Flow::Continue => {}
        other => return other,
    }
    if !pending.is_empty() {
        pending.push_back(frame);
        while pending.len() >= max_pending {
            match blocking_send_front(frame_tx, cmd_rx, pending) {
                Flow::Continue => {}
                other => return other,
            }
        }
        return Flow::Continue;
    }

    match frame_tx.try_send(frame) {
        Ok(()) => Flow::Continue,
        Err(crossbeam_channel::TrySendError::Disconnected(_)) => Flow::Stop,
        Err(crossbeam_channel::TrySendError::Full(frame)) => match cmd_rx.try_recv() {
            Ok(VideoCommand::Seek { target, precise }) => Flow::Seek(target, precise),
            Ok(VideoCommand::Stop) | Err(TryRecvError::Disconnected) => Flow::Stop,
            Err(TryRecvError::Empty) => {
                pending.push_back(frame);
                Flow::Continue
            }
        },
    }
}

fn blocking_send_front(
    frame_tx: &Sender<VideoFrame>,
    cmd_rx: &Receiver<VideoCommand>,
    pending: &mut VecDeque<VideoFrame>,
) -> Flow {
    let Some(frame) = pending.pop_front() else {
        return Flow::Continue;
    };
    crossbeam_channel::select! {
        send(frame_tx, frame) -> res => if res.is_err() { Flow::Stop } else { Flow::Continue },
        recv(cmd_rx) -> msg => match msg {
            Ok(VideoCommand::Seek { target, precise }) => Flow::Seek(target, precise),
            Ok(VideoCommand::Stop) | Err(_) => Flow::Stop,
        },
    }
}

struct Tempo {
    graph: ffmpeg::filter::Graph,
    next_pts: i64,
}

impl Tempo {
    fn for_clock(params: &AudioParams) -> Result<Option<Self>, ffmpeg::Error> {
        let speed = params.clock.speed();
        if speed == 1.0 {
            return Ok(None);
        }
        let rate = params.sample_rate;
        let layout = if params.channels == 1 {
            "mono"
        } else {
            "stereo"
        };
        let find = |name| ffmpeg::filter::find(name).ok_or(ffmpeg::Error::FilterNotFound);
        let mut graph = ffmpeg::filter::Graph::new();
        graph.add(
            &find("abuffer")?,
            "in",
            &format!(
                "time_base=1/{rate}:sample_rate={rate}:sample_fmt=flt:channel_layout={layout}"
            ),
        )?;
        graph.add(&find("abuffersink")?, "out", "")?;
        graph.output("in", 0)?.input("out", 0)?.parse(&format!(
            "atempo={speed},aformat=sample_fmts=flt:channel_layouts={layout}"
        ))?;
        graph.validate()?;
        Ok(Some(Self { graph, next_pts: 0 }))
    }

    fn push(&mut self, frame: &mut ffmpeg::frame::Audio) -> Result<(), ffmpeg::Error> {
        frame.set_pts(Some(self.next_pts));
        self.next_pts += frame.samples() as i64;
        match self.graph.get("in") {
            Some(mut ctx) => ctx.source().add(frame),
            None => Err(ffmpeg::Error::FilterNotFound),
        }
    }

    fn pull(&mut self, out: &mut ffmpeg::frame::Audio) -> bool {
        self.graph
            .get("out")
            .is_some_and(|mut ctx| ctx.sink().frame(out).is_ok())
    }
}

fn push_audio_frame(
    params: &mut AudioParams,
    cmd_rx: &Receiver<VideoCommand>,
    frame: &ffmpeg::frame::Audio,
) -> Flow {
    let count = frame.samples() * params.channels as usize;
    let samples: &[f32] = bytemuck::cast_slice(&frame.data(0)[..count * 4]);
    push_audio(params, cmd_rx, samples)
}

fn push_audio(
    params: &mut AudioParams,
    cmd_rx: &Receiver<VideoCommand>,
    mut samples: &[f32],
) -> Flow {
    while !samples.is_empty() {
        match cmd_rx.try_recv() {
            Ok(VideoCommand::Seek { target, precise }) => return Flow::Seek(target, precise),
            Ok(VideoCommand::Stop) | Err(TryRecvError::Disconnected) => return Flow::Stop,
            Err(TryRecvError::Empty) => {}
        }
        let pushed = params.producer.push_slice(samples);
        samples = &samples[pushed..];
        if !samples.is_empty() {
            if params.clock.is_failed() {
                break;
            }
            if !params.clock.is_playing() {
                params.clock.mark_dropped();
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Flow::Continue
}

fn decode_loop(
    info: VideoInfo,
    frame_tx: Sender<VideoFrame>,
    cmd_rx: Receiver<VideoCommand>,
    audio: Option<AudioParams>,
    eos: Arc<AtomicBool>,
) {
    if let Err(e) = run_decode(&info, &frame_tx, &cmd_rx, audio, &eos) {
        eprintln!("video decode ended: {e}");
    }
}

fn run_decode(
    info: &VideoInfo,
    frame_tx: &Sender<VideoFrame>,
    cmd_rx: &Receiver<VideoCommand>,
    mut audio: Option<AudioParams>,
    eos: &Arc<AtomicBool>,
) -> Result<(), ImageError> {
    init_ffmpeg()?;
    let mut ictx = ffmpeg::format::input(&info.path).map_err(err)?;
    let origin = stream_origin(&ictx);

    let stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| err("no video stream"))?;
    let video_index = stream.index();
    let time_base = stream.time_base();
    let tb = if time_base.denominator() != 0 {
        time_base.numerator() as f64 / time_base.denominator() as f64
    } else {
        0.0
    };

    let mut decoder_ctx =
        ffmpeg::codec::context::Context::from_parameters(stream.parameters()).map_err(err)?;
    decoder_ctx.set_threading(ffmpeg::codec::threading::Config::kind(
        ffmpeg::codec::threading::Type::Frame,
    ));
    let mut decoder = decoder_ctx.decoder().video().map_err(err)?;

    let mut scaler = FrameScaler::new(info.width, info.height);

    let mut audio_index = None;
    let mut audio_decoder = None;
    let mut resampler = None;
    let mut audio_tb = 0.0;
    if let Some(params) = &audio
        && let Some(astream) = ictx.streams().best(ffmpeg::media::Type::Audio)
    {
        let adec = ffmpeg::codec::context::Context::from_parameters(astream.parameters())
            .map_err(err)?
            .decoder()
            .audio()
            .map_err(err)?;
        let resamp = Resampler::get(
            adec.format(),
            adec.channel_layout(),
            adec.rate(),
            Sample::F32(SampleType::Packed),
            target_layout(params.channels),
            params.sample_rate,
        )
        .map_err(err)?;
        let atb = astream.time_base();
        audio_tb = if atb.denominator() != 0 {
            atb.numerator() as f64 / atb.denominator() as f64
        } else {
            0.0
        };
        audio_index = Some(astream.index());
        audio_decoder = Some(adec);
        resampler = Some(resamp);
    }
    let build_tempo = |params: &AudioParams| {
        Tempo::for_clock(params).map_err(|e| eprintln!("audio tempo filter failed: {e}"))
    };
    let mut tempo = audio.as_ref().map_or(Ok(None), build_tempo);
    let mut stretched = ffmpeg::frame::Audio::empty();

    let mut decoded = ffmpeg::frame::Video::empty();
    let mut decoded_audio = ffmpeg::frame::Audio::empty();
    let mut rgba = ffmpeg::frame::Video::empty();
    let mut epoch: u64 = 0;
    let mut seek_target = Duration::ZERO;
    let mut pending_seek: Option<(Duration, bool)> = None;
    let mut pending_frames: VecDeque<VideoFrame> = VecDeque::new();
    let max_pending = pending_len(info.width, info.height);
    let mut lead = Duration::ZERO;
    let mut retry = false;
    let mut verify_landing = false;

    'outer: loop {
        if let Some((target, precise)) = pending_seek.take() {
            if !std::mem::take(&mut retry) {
                lead = Duration::ZERO;
                epoch += 1;
            }
            let from = target.saturating_sub(lead);
            verify_landing = precise && !from.is_zero() && lead < MAX_SEEK_LEAD;
            let ts = (from + origin).as_micros() as i64;
            ictx.seek(ts, ..ts).map_err(err)?;
            pending_frames.clear();
            decoder.flush();
            if let Some(adec) = audio_decoder.as_mut() {
                adec.flush();
            }
            if let Some(params) = &audio {
                tempo = build_tempo(params);
                params.clock.request_clear();
                let deadline = Instant::now() + Duration::from_millis(50);
                while params.clock.clear_pending()
                    && !params.clock.is_failed()
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            eos.store(false, Ordering::Relaxed);
            seek_target = if precise { target } else { Duration::ZERO };
        }

        let mut next_seek: Option<(Duration, bool)> = None;
        'packets: for (stream, packet) in ictx.packets() {
            match cmd_rx.try_recv() {
                Ok(VideoCommand::Stop) => return Ok(()),
                Ok(VideoCommand::Seek { target, precise }) => {
                    next_seek = Some((target, precise));
                    break 'packets;
                }
                Err(_) => {}
            }

            if let Flow::Stop = drain_pending(frame_tx, &mut pending_frames) {
                return Ok(());
            }

            let index = stream.index();
            if index == video_index {
                if decoder.send_packet(&packet).is_err() {
                    continue;
                }
                while decoder.receive_frame(&mut decoded).is_ok() {
                    let pts = ts_to_duration(decoded.pts().or_else(|| decoded.timestamp()), tb)
                        .saturating_sub(origin);
                    if std::mem::take(&mut verify_landing) && pts > seek_target {
                        lead = (lead * 2).max(Duration::from_millis(500));
                        retry = true;
                        next_seek = Some((seek_target, true));
                        break 'packets;
                    }
                    if pts < seek_target {
                        continue;
                    }
                    let Ok(frame) = build_frame(&mut scaler, &decoded, &mut rgba, pts, epoch)
                    else {
                        continue;
                    };
                    match send_frame(frame_tx, cmd_rx, &mut pending_frames, frame, max_pending) {
                        Flow::Continue => {}
                        Flow::Stop => return Ok(()),
                        Flow::Seek(target, precise) => {
                            next_seek = Some((target, precise));
                            break 'packets;
                        }
                    }
                }
            } else if Some(index) == audio_index
                && let (Some(adec), Some(resamp), Some(params)) =
                    (audio_decoder.as_mut(), resampler.as_mut(), audio.as_mut())
            {
                if adec.send_packet(&packet).is_err() {
                    continue;
                }
                while adec.receive_frame(&mut decoded_audio).is_ok() {
                    let apts = ts_to_duration(
                        decoded_audio.pts().or_else(|| decoded_audio.timestamp()),
                        audio_tb,
                    )
                    .saturating_sub(origin);
                    if apts < seek_target {
                        continue;
                    }
                    let mut out = ffmpeg::frame::Audio::empty();
                    if resamp.run(&decoded_audio, &mut out).is_err() {
                        continue;
                    }
                    let flow = match tempo.as_mut() {
                        Ok(None) => push_audio_frame(params, cmd_rx, &out),
                        Ok(Some(t)) => {
                            if t.push(&mut out).is_err() {
                                continue;
                            }
                            let mut flow = Flow::Continue;
                            while matches!(flow, Flow::Continue) && t.pull(&mut stretched) {
                                flow = push_audio_frame(params, cmd_rx, &stretched);
                            }
                            flow
                        }
                        Err(()) => Flow::Continue,
                    };
                    match flow {
                        Flow::Continue => {}
                        Flow::Stop => return Ok(()),
                        Flow::Seek(target, precise) => {
                            next_seek = Some((target, precise));
                            break 'packets;
                        }
                    }
                }
            }
        }

        if let Some(seek) = next_seek {
            pending_seek = Some(seek);
            continue 'outer;
        }

        let _ = decoder.send_eof();
        while decoder.receive_frame(&mut decoded).is_ok() {
            let pts = ts_to_duration(decoded.pts().or_else(|| decoded.timestamp()), tb)
                .saturating_sub(origin);
            if pts < seek_target {
                continue;
            }
            let Ok(frame) = build_frame(&mut scaler, &decoded, &mut rgba, pts, epoch) else {
                continue;
            };
            match send_frame(frame_tx, cmd_rx, &mut pending_frames, frame, max_pending) {
                Flow::Continue => {}
                Flow::Stop => return Ok(()),
                Flow::Seek(target, precise) => {
                    pending_seek = Some((target, precise));
                    continue 'outer;
                }
            }
        }
        loop {
            match drain_pending(frame_tx, &mut pending_frames) {
                Flow::Stop => return Ok(()),
                _ if pending_frames.is_empty() => break,
                _ => match cmd_rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(VideoCommand::Seek { target, precise }) => {
                        pending_seek = Some((target, precise));
                        continue 'outer;
                    }
                    Ok(VideoCommand::Stop)
                    | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        return Ok(());
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                },
            }
        }
        eos.store(true, Ordering::Release);

        match cmd_rx.recv() {
            Ok(VideoCommand::Seek { target, precise }) => pending_seek = Some((target, precise)),
            Ok(VideoCommand::Stop) | Err(_) => return Ok(()),
        }
    }
}

fn target_layout(channels: u16) -> ffmpeg::ChannelLayout {
    match channels {
        1 => ffmpeg::ChannelLayout::MONO,
        _ => ffmpeg::ChannelLayout::STEREO,
    }
}

pub(crate) fn stream_origin(ictx: &ffmpeg::format::context::Input) -> Duration {
    let start = unsafe { (*ictx.as_ptr()).start_time };
    if start == ffmpeg::ffi::AV_NOPTS_VALUE || start <= 0 {
        Duration::ZERO
    } else {
        Duration::from_micros(start as u64)
    }
}

fn ts_to_duration(ts: Option<i64>, tb: f64) -> Duration {
    Duration::from_secs_f64(ts.unwrap_or(0).max(0) as f64 * tb)
}

type ScalerKey = (Pixel, u32, u32, ffmpeg::color::Space, ffmpeg::color::Range);

pub(crate) struct FrameScaler {
    out: (u32, u32),
    from: Option<ScalerKey>,
    scaler: Option<Scaler>,
}

/// The YUV matrix to decode with: the frame's own, or for an untagged frame
/// BT.709 above SD sizes and BT.601 below, by the same rule as mpv. The width
/// counts because a widescreen HD film can be only 544 lines tall.
fn decode_matrix(space: ffmpeg::color::Space, width: u32, height: u32) -> ffmpeg::color::Space {
    use ffmpeg::color::Space;
    match space {
        Space::Unspecified | Space::Reserved if width >= 1280 || height > 576 => Space::BT709,
        Space::Unspecified | Space::Reserved => Space::BT470BG,
        s => s,
    }
}

/// Tells swscale the frame's matrix and range. Without this it assumes BT.601
/// limited range for every YUV format, which shifts the hues of HD video and
/// lifts the blacks of full-range video.
fn set_colorspace(scaler: &mut Scaler, key: ScalerKey) {
    use ffmpeg::ffi;
    let (format, width, height, space, range) = key;
    // SAFETY: av_pix_fmt_desc_get returns a static descriptor or null.
    let desc = unsafe { ffi::av_pix_fmt_desc_get(format.into()) };
    if desc.is_null() {
        return;
    }
    // SAFETY: desc is non-null and points to a static descriptor.
    let flags = unsafe { (*desc).flags };
    let channels = unsafe { (*desc).nb_components };
    if flags & ffi::AV_PIX_FMT_FLAG_RGB as u64 != 0 || channels < 3 {
        return;
    }
    let matrix = ffi::AVColorSpace::from(decode_matrix(space, width, height)) as i32;
    let full = range == ffmpeg::color::Range::JPEG
        || matches!(
            format,
            Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P | Pixel::YUVJ440P | Pixel::YUVJ411P
        );
    // SAFETY: the context is live for the call, and sws_getCoefficients
    // returns a static table for any index (an unknown one gives BT.601).
    unsafe {
        ffi::sws_setColorspaceDetails(
            scaler.as_mut_ptr(),
            ffi::sws_getCoefficients(matrix),
            full as i32,
            ffi::sws_getCoefficients(ffi::SWS_CS_DEFAULT),
            1,
            0,
            1 << 16,
            1 << 16,
        );
    }
}

impl FrameScaler {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            out: (width, height),
            from: None,
            scaler: None,
        }
    }

    pub(crate) fn run(
        &mut self,
        frame: &ffmpeg::frame::Video,
        rgba: &mut ffmpeg::frame::Video,
    ) -> Result<(), ImageError> {
        let from = (
            frame.format(),
            frame.width(),
            frame.height(),
            frame.color_space(),
            frame.color_range(),
        );
        if self.from != Some(from) || self.scaler.is_none() {
            if from.0 == Pixel::None || from.1 == 0 || from.2 == 0 {
                return Err(err("decoded frame has no pixel format or size"));
            }
            let mut scaler = Scaler::get(
                from.0,
                from.1,
                from.2,
                Pixel::RGBA,
                self.out.0,
                self.out.1,
                Flags::BILINEAR,
            )
            .map_err(err)?;
            set_colorspace(&mut scaler, from);
            self.scaler = Some(scaler);
            self.from = Some(from);
        }
        self.scaler
            .as_mut()
            .expect("built above")
            .run(frame, rgba)
            .map_err(err)
    }
}

fn build_frame(
    scaler: &mut FrameScaler,
    decoded: &ffmpeg::frame::Video,
    rgba: &mut ffmpeg::frame::Video,
    pts: Duration,
    epoch: u64,
) -> Result<VideoFrame, ImageError> {
    let data = frame_to_image(scaler, decoded, rgba)?;
    Ok(VideoFrame { data, pts, epoch })
}

fn frame_to_image(
    scaler: &mut FrameScaler,
    frame: &ffmpeg::frame::Video,
    rgba: &mut ffmpeg::frame::Video,
) -> Result<Arc<ImageData>, ImageError> {
    scaler.run(frame, rgba)?;

    let width = rgba.width();
    let height = rgba.height();
    let stride = rgba.stride(0);
    let pixels_in = rgba.data(0);
    let row_bytes = (width * 4) as usize;

    let pixels = if stride == row_bytes {
        pixels_in[..row_bytes * height as usize].to_vec()
    } else {
        let mut pixels = Vec::with_capacity(row_bytes * height as usize);
        for y in 0..height as usize {
            let start = y * stride;
            pixels.extend_from_slice(&pixels_in[start..start + row_bytes]);
        }
        pixels
    };

    Ok(Arc::new(ImageData::new(pixels, width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn clip(name: &str, args: &[&str]) -> Option<PathBuf> {
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/ffmpeg/bin/ffmpeg.exe");
        if !exe.exists() {
            eprintln!("vendored ffmpeg.exe not found, skipping");
            return None;
        }
        let dir = std::env::temp_dir().join("bloom_video_playback_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let status = Command::new(exe)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .arg(&path)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "generating {name} failed");
        Some(path)
    }

    fn open_within(path: &Path, limit: Duration) -> Option<Result<(), String>> {
        let path = path.to_path_buf();
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            let result = probe_video(&path)
                .and_then(VideoState::new)
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
        rx.recv_timeout(limit).ok()
    }

    /// A lossless 4:4:4 clip of solid `color`, encoded with the given matrix
    /// and range and tagged with them, decoded back to its first frame.
    fn decoded_color(name: &str, color: &str, matrix: &str, range: &str) -> Option<[u8; 3]> {
        let path = clip(
            name,
            &[
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:size=64x64:rate=10:duration=1"),
                "-vf",
                &format!("scale=out_color_matrix={matrix}:out_range={range},format=yuv444p"),
                "-colorspace",
                matrix,
                "-color_range",
                range,
                "-c:v",
                "ffv1",
            ],
        )?;
        let v = VideoState::new(probe_video(&path).expect("probe")).expect("open");
        let px = v.current.pixels_snapshot();
        let o = (32 * 64 + 32) * 4;
        Some([px[o], px[o + 1], px[o + 2]])
    }

    fn assert_close(what: &str, got: [u8; 3], want: [u8; 3]) {
        let worst = (0..3).map(|i| got[i].abs_diff(want[i])).max().unwrap();
        assert!(worst <= 3, "{what}: decoded {got:?}, expected {want:?}");
    }

    #[test]
    fn a_bt709_video_decodes_with_the_bt709_matrix() {
        for (color, want) in [
            ("0xC02020", [0xC0, 0x20, 0x20]),
            ("0x20C020", [0x20, 0xC0, 0x20]),
        ] {
            let Some(got) = decoded_color(&format!("bt709_{color}.mkv"), color, "bt709", "tv")
            else {
                return;
            };
            assert_close(&format!("bt709 {color}"), got, want);
        }
    }

    #[test]
    fn a_full_range_video_keeps_its_blacks_and_whites() {
        for (color, want) in [("0x404040", [0x40; 3]), ("0xE0E0E0", [0xE0; 3])] {
            let Some(got) = decoded_color(&format!("pc_{color}.mkv"), color, "bt470bg", "pc")
            else {
                return;
            };
            assert_close(&format!("full range {color}"), got, want);
        }
    }

    #[test]
    fn an_untagged_widescreen_hd_video_uses_the_hd_matrix() {
        use ffmpeg::color::Space;
        let guess = |w, h| decode_matrix(Space::Unspecified, w, h);
        for (w, h) in [(1280, 544), (1920, 800), (1280, 720), (960, 720)] {
            assert_eq!(guess(w, h), Space::BT709, "{w}x{h}");
        }
        for (w, h) in [(720, 576), (720, 480), (640, 360)] {
            assert_eq!(guess(w, h), Space::BT470BG, "{w}x{h}");
        }
        assert_eq!(decode_matrix(Space::BT470BG, 1920, 1080), Space::BT470BG);
    }

    #[test]
    fn a_nonsense_pixel_shape_is_ignored() {
        assert_eq!(stretch(1920, 1080, 0.01), (1920, 1080));
        assert_eq!(stretch(1920, 1080, 100.0), (1920, 1080));
        assert_eq!(stretch(720, 480, 32.0 / 27.0), (853, 480));
        assert_eq!(stretch(720, 480, 8.0 / 9.0), (720, 540));
    }

    #[test]
    fn an_anamorphic_video_opens_at_its_display_shape() {
        let Some(path) = clip(
            "anamorphic.mkv",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=720x480:rate=10:duration=1",
                "-vf",
                "setsar=32/27",
                "-c:v",
                "ffv1",
            ],
        ) else {
            return;
        };
        let info = probe_video(&path).expect("probe");
        assert_eq!((info.width, info.height), (853, 480));
        let v = VideoState::new(info).expect("open");
        assert_eq!(v.current_pixels().len(), 853 * 480 * 4);
    }

    #[test]
    fn decoded_frames_held_at_once_stay_near_the_budget() {
        let held = |w, h| {
            let frames = frame_buffer_len(w, h) + pending_len(w, h) + history_len(w, h);
            (frames, frames * (w * h * 4) as usize)
        };
        assert_eq!(held(1920, 1080).0, 48 + 24 + 16, "HD keeps its full queues");
        for (w, h) in [(3840, 2160), (7680, 4320)] {
            let (_, bytes) = held(w, h);
            assert!(
                bytes <= 1800 * MIB,
                "{w}x{h} video holds {} MiB of decoded frames",
                bytes / MIB
            );
        }
    }

    #[test]
    fn opening_a_video_with_no_frames_fails_instead_of_hanging() {
        let Some(path) = clip(
            "no_frames.avi",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x32:rate=10",
                "-frames:v",
                "0",
                "-c:v",
                "mjpeg",
            ],
        ) else {
            return;
        };
        match open_within(&path, Duration::from_secs(10)) {
            Some(Err(_)) => {}
            Some(Ok(())) => panic!("a video with no frames opened as if it had one"),
            None => panic!(
                "opening a video with no frames hung: the decode thread waits for a \
                 command at end of file while the UI thread waits for a first frame"
            ),
        }
    }

    fn offset_ts() -> Option<PathBuf> {
        clip(
            "offset.ts",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x32:rate=10:duration=3",
                "-c:v",
                "mpeg2video",
                "-g",
                "5",
                "-output_ts_offset",
                "10",
                "-f",
                "mpegts",
            ],
        )
    }

    fn landed(v: &mut VideoState) -> Duration {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if v.present().is_some() {
                return v.position();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the seek never landed");
    }

    fn stretched_length(speed: f32) -> Option<usize> {
        let (params, _consumer) = super::super::audio::detached_params(48_000, 2, 1024);
        params.clock.set_speed(speed);
        let mut tempo = Tempo::for_clock(&params).expect("build the tempo filter")?;
        let mut stretched = ffmpeg::frame::Audio::empty();
        let mut total = 0;
        for chunk in 0..50 {
            let mut frame = ffmpeg::frame::Audio::new(
                Sample::F32(SampleType::Packed),
                960,
                ffmpeg::ChannelLayout::STEREO,
            );
            frame.set_rate(48_000);
            let samples: &mut [f32] = bytemuck::cast_slice_mut(frame.data_mut(0));
            for (i, s) in samples.iter_mut().enumerate() {
                let t = (chunk * 960 + i / 2) as f32 / 48_000.0;
                *s = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
            }
            tempo.push(&mut frame).expect("push");
            while tempo.pull(&mut stretched) {
                total += stretched.samples();
            }
        }
        Some(total)
    }

    #[test]
    fn the_tempo_filter_shortens_and_lengthens_the_sound_by_the_speed() {
        init_ffmpeg().unwrap();
        assert_eq!(stretched_length(1.0), None, "normal speed builds no filter");
        let fast = stretched_length(2.0).unwrap();
        assert!(
            (22_000..=24_100).contains(&fast),
            "a second of sound at 2x came out as {fast} samples, not about 24000"
        );
        let slow = stretched_length(0.5).unwrap();
        assert!(
            (92_000..=96_100).contains(&slow),
            "a second of sound at 0.5x came out as {slow} samples, not about 96000"
        );
    }

    #[test]
    fn a_silent_video_at_double_speed_runs_its_clock_twice_as_fast() {
        let Some(path) = clip(
            "speed.mp4",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x32:rate=25:duration=5",
                "-c:v",
                "mpeg2video",
            ],
        ) else {
            return;
        };
        let mut v = VideoState::new(probe_video(&path).expect("probe")).expect("open");
        v.set_speed(2.0);
        v.play();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(600) {
            v.present();
            std::thread::sleep(Duration::from_millis(5));
        }
        let at = v.position();
        assert!(
            (Duration::from_millis(1000)..Duration::from_millis(1500)).contains(&at),
            "after 600ms at 2x the video is at {at:?}, not about 1.2s"
        );
    }

    #[test]
    #[ignore = "real-time audio: a busy machine or a cold first run after a build makes it fail; run it alone with --ignored, twice"]
    fn a_video_with_sound_at_double_speed_keeps_its_clock_on_the_stretched_sound() {
        let Some(path) = clip(
            "speed_audio.mp4",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x32:rate=25:duration=6",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=6",
                "-c:v",
                "mpeg2video",
                "-c:a",
                "aac",
                "-shortest",
            ],
        ) else {
            return;
        };
        let mut v = VideoState::new(probe_video(&path).expect("probe")).expect("open");
        v.set_volume(0.0);
        if !v.has_audio() {
            eprintln!("no audio device, so only the silent clock was checked");
        }
        v.set_speed(2.0);
        landed(&mut v);
        v.play();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(800) {
            v.present();
            std::thread::sleep(Duration::from_millis(5));
        }
        let at = v.master_now();
        assert!(
            (Duration::from_millis(1200)..Duration::from_millis(2000)).contains(&at),
            "after 800ms at 2x the clock is at {at:?}, not about 1.6s"
        );
    }

    #[test]
    fn a_stream_that_starts_late_plays_from_zero() {
        let Some(path) = offset_ts() else {
            return;
        };
        let info = probe_video(&path).expect("probe");
        let mut v = VideoState::new(info).expect("open");
        assert!(
            v.position() < Duration::from_millis(200),
            "the first frame of a stream whose timestamps start at 11.4s is at \
             {:?}, but duration, scrub and trim all count from zero",
            v.position()
        );
        v.seek(Duration::from_secs(2), true);
        let at = landed(&mut v);
        assert!(
            (Duration::from_millis(1950)..Duration::from_millis(2200)).contains(&at),
            "a precise seek to 2s landed at {at:?}"
        );
    }

    #[test]
    fn frame_steps_follow_a_low_frame_rate() {
        let Some(path) = clip(
            "ten_fps.mp4",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x32:rate=10:duration=3",
                "-c:v",
                "mpeg2video",
                "-g",
                "5",
            ],
        ) else {
            return;
        };
        let mut v = VideoState::new(probe_video(&path).expect("probe")).expect("open");
        v.seek(Duration::from_secs(1), true);
        assert_eq!(landed(&mut v), Duration::from_secs(1));
        v.step(false);
        assert!(
            (v.position().as_secs_f64() - 0.9).abs() < 0.02,
            "stepping back from 1.0s in a 10 fps clip should show 0.9s, showed {:?}",
            v.position()
        );

        let last = v.duration().saturating_sub(v.frame_interval());
        v.seek(last, true);
        let at = landed(&mut v);
        assert!(
            (at.as_secs_f64() - 2.9).abs() < 0.02,
            "seeking one frame before the end of a 10 fps clip should show the last \
             frame at 2.9s, showed {at:?}"
        );
    }

    fn walk_to_end(v: &mut VideoState) -> Duration {
        let mut misses = 0;
        while misses < 5 && !v.is_ended() {
            match v.step(true) {
                Some(_) => misses = 0,
                None => misses += 1,
            }
        }
        v.position()
    }

    #[test]
    fn a_stream_that_changes_size_plays_to_the_end() {
        let part = |name: &str, size: &str, offset: &str| {
            let src = format!("testsrc=size={size}:rate=10:duration=1");
            clip(
                name,
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    &src,
                    "-c:v",
                    "mpeg2video",
                    "-g",
                    "5",
                    "-output_ts_offset",
                    offset,
                    "-f",
                    "mpegts",
                ],
            )
        };
        let (Some(a), Some(b)) = (
            part("size_a.ts", "32x32", "0"),
            part("size_b.ts", "64x48", "1"),
        ) else {
            return;
        };
        let path = a.with_file_name("size_change.ts");
        let mut joined = std::fs::read(&a).unwrap();
        joined.extend(std::fs::read(&b).unwrap());
        std::fs::write(&path, joined).unwrap();
        let mut v = VideoState::new(probe_video(&path).expect("probe")).expect("open");
        let end = walk_to_end(&mut v);
        assert!(
            end >= Duration::from_millis(1800),
            "playback of a stream whose frame size changes at 1s stopped at {end:?}"
        );
        assert_eq!(
            (v.current.width, v.current.height),
            (v.info.width, v.info.height),
            "frames after the size change must keep the size the video opened at"
        );
    }

    fn orphaned(awaiting_seek: bool) -> VideoState {
        let (frame_tx, frame_rx) = crossbeam_channel::bounded(1);
        drop(frame_tx);
        let (cmd_tx, _) = crossbeam_channel::unbounded();
        VideoState {
            info: VideoInfo {
                path: PathBuf::new(),
                width: 1,
                height: 1,
                duration: Duration::from_secs(10),
                avg_fps: 10.0,
                frame_count: 100,
                has_audio: false,
                rotation: 0,
                meta: VideoMeta::default(),
            },
            current: Arc::new(ImageData::new(vec![0; 4], 1, 1)),
            frame_rx,
            cmd_tx,
            decode_thread: None,
            audio: None,
            clock: AvClock::new(),
            eos: Arc::new(AtomicBool::new(false)),
            frames: VecDeque::new(),
            cursor: 0,
            position: Duration::ZERO,
            expected_epoch: 0,
            awaiting_seek,
            stepped: false,
            ended: false,
            stall_clock: None,
            decoder_gone: false,
            speed: 1.0,
        }
    }

    #[test]
    fn playback_ends_when_the_decode_thread_is_gone() {
        let mut seeking = orphaned(false);
        seeking.seek(Duration::from_secs(1), true);
        let mut playing = orphaned(false);
        playing.play();
        for _ in 0..3 {
            seeking.present();
            playing.present();
        }
        assert!(
            seeking.is_ended() && !seeking.is_seeking(),
            "a seek sent to a decode thread that has exited must end playback, \
             not wait on it forever"
        );
        assert!(
            playing.is_ended(),
            "playback must end once the decode thread has exited"
        );
    }

    fn full_ring() -> (AudioParams, ringbuf::HeapCons<f32>) {
        let (mut params, consumer) = super::super::audio::detached_params(48_000, 2, 64);
        params.producer.push_slice(&[0.0; 64]);
        (params, consumer)
    }

    fn push_within(mut params: AudioParams, limit: Duration) -> Option<AudioParams> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            let (_cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<VideoCommand>();
            push_audio(&mut params, &cmd_rx, &[0.5; 32]);
            let _ = tx.send(params);
        });
        rx.recv_timeout(limit).ok()
    }

    #[test]
    fn audio_dropped_while_paused_is_remembered_for_resync() {
        let (params, _consumer) = full_ring();
        let params = push_within(params, Duration::from_secs(2)).expect("paused push returns");
        assert!(
            params.clock.take_dropped(),
            "audio discarded while paused must be recorded, or resuming plays the \
             sound ahead of the picture by however much was thrown away"
        );
        assert!(!params.clock.take_dropped(), "taking the flag clears it");
    }

    #[test]
    fn a_lost_audio_device_does_not_stall_decoding() {
        let (params, _consumer) = full_ring();
        params.clock.play();
        params.clock.mark_failed();
        assert!(
            push_within(params, Duration::from_secs(2)).is_some(),
            "with the audio device gone nothing drains the ring, so waiting for room \
             blocks the decode thread and freezes the picture"
        );
    }
}

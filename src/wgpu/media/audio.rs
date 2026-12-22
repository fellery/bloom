//! Audio output for video playback, and the clock the video follows.
//!
//! The clock counts samples the device has consumed, which is the only
//! authority on how far playback has really got. Between callbacks it
//! interpolates with wall time and reports whichever is further ahead, so the
//! position never sits still between two callbacks and never steps backward.
//!
//! The decode thread fills the ring ahead of playback. While paused it drops
//! what does not fit rather than wait, so stepping frames still works, and
//! marks the clock dropped; resuming then re-seeks, because the clock counts
//! only samples played and the discarded stretch would otherwise put the sound
//! ahead of the picture for good. A stream error marks the clock failed: the
//! callback never runs again, so nothing will drain the ring, and the decode
//! thread must stop waiting for room in it.
//!
//! At a playback speed other than 1 the decode thread time-stretches the sound
//! before it reaches the ring, so each sample played stands for speed samples
//! of the stream, and the clock scales both its count and its wall-time
//! interpolation by the same factor. The speed only changes together with a
//! seek, which empties the ring and restarts the count, so no sample stretched
//! at one speed is ever counted at another.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use image::ImageError;
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Split};

fn err(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> ImageError {
    ImageError::IoError(std::io::Error::other(e))
}

pub struct AudioClock {
    sample_rate: u32,
    playing: AtomicBool,
    samples_played: AtomicU64,
    base_us: AtomicU64,
    clear: AtomicBool,
    volume: AtomicU32,
    origin: Instant,
    last_advance_us: AtomicU64,
    last_pos_us: AtomicU64,
    dropped: AtomicBool,
    failed: AtomicBool,
    speed: AtomicU32,
}

impl AudioClock {
    fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            playing: AtomicBool::new(false),
            samples_played: AtomicU64::new(0),
            base_us: AtomicU64::new(0),
            clear: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            origin: Instant::now(),
            last_advance_us: AtomicU64::new(0),
            last_pos_us: AtomicU64::new(0),
            dropped: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            speed: AtomicU32::new(1.0f32.to_bits()),
        }
    }

    pub fn speed(&self) -> f32 {
        f32::from_bits(self.speed.load(Ordering::Relaxed))
    }

    pub(crate) fn set_speed(&self, speed: f32) {
        self.speed.store(speed.to_bits(), Ordering::Relaxed);
    }

    fn sample_position(&self) -> Duration {
        let frames = self.samples_played.load(Ordering::Relaxed);
        let base_us = self.base_us.load(Ordering::Relaxed);
        Duration::from_micros(base_us)
            + Duration::from_secs_f64(frames as f64 * self.speed() as f64 / self.sample_rate as f64)
    }

    fn position(&self) -> Duration {
        let sample_pos = self.sample_position();
        if !self.playing.load(Ordering::Relaxed) {
            return sample_pos;
        }
        let last_advance = self.last_advance_us.load(Ordering::Relaxed);
        let last_pos = self.last_pos_us.load(Ordering::Relaxed);
        let now_us = self.origin.elapsed().as_micros() as u64;
        let wall_us = (now_us.saturating_sub(last_advance) as f64 * self.speed() as f64) as u64;
        let wall_pos = Duration::from_micros(last_pos.saturating_add(wall_us));
        sample_pos.max(wall_pos)
    }

    fn mark_advanced(&self) {
        self.last_pos_us
            .store(self.sample_position().as_micros() as u64, Ordering::Relaxed);
        self.last_advance_us
            .store(self.origin.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    pub(crate) fn play(&self) {
        self.mark_advanced();
        self.playing.store(true, Ordering::Relaxed);
    }

    fn pause(&self) {
        self.playing.store(false, Ordering::Relaxed);
    }

    fn seek_reset(&self, target: Duration) {
        self.base_us
            .store(target.as_micros() as u64, Ordering::Relaxed);
        self.samples_played.store(0, Ordering::Relaxed);
        self.clear.store(true, Ordering::Release);
        self.mark_advanced();
    }

    pub fn request_clear(&self) {
        self.clear.store(true, Ordering::Release);
    }

    pub fn clear_pending(&self) -> bool {
        self.clear.load(Ordering::Acquire)
    }

    pub fn mark_dropped(&self) {
        self.dropped.store(true, Ordering::Relaxed);
    }

    pub fn take_dropped(&self) -> bool {
        self.dropped.swap(false, Ordering::Relaxed)
    }

    pub fn mark_failed(&self) {
        self.failed.store(true, Ordering::Release);
    }

    pub fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    pub fn set_base(&self, target: Duration) {
        self.base_us
            .store(target.as_micros() as u64, Ordering::Relaxed);
        self.mark_advanced();
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }
}

pub struct AudioParams {
    pub producer: ringbuf::HeapProd<f32>,
    pub clock: Arc<AudioClock>,
    pub sample_rate: u32,
    pub channels: u16,
}

pub struct AudioOutput {
    _stream: cpal::Stream,
    clock: Arc<AudioClock>,
}

impl AudioOutput {
    pub fn new() -> Result<(Self, AudioParams), ImageError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| err("no audio output device"))?;
        let default_cfg = device.default_output_config().map_err(err)?;

        let sample_rate = default_cfg.sample_rate().0;
        let channels: u16 = 2;
        let config = cpal::StreamConfig {
            channels,
            sample_rate: cpal::SampleRate(sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let capacity = sample_rate as usize * channels as usize * 2;
        let rb = HeapRb::<f32>::new(capacity);
        let (producer, mut consumer) = rb.split();

        let clock = Arc::new(AudioClock::new(sample_rate));
        let cb_clock = Arc::clone(&clock);
        let err_clock = Arc::clone(&clock);

        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    if cb_clock.clear.swap(false, Ordering::AcqRel) {
                        consumer.clear();
                        cb_clock.samples_played.store(0, Ordering::Relaxed);
                    }
                    if !cb_clock.playing.load(Ordering::Relaxed) {
                        data.iter_mut().for_each(|s| *s = 0.0);
                        return;
                    }
                    let popped = consumer.pop_slice(data);
                    let volume = f32::from_bits(cb_clock.volume.load(Ordering::Relaxed));
                    if volume != 1.0 {
                        for s in data[..popped].iter_mut() {
                            *s = (*s * volume).clamp(-1.0, 1.0);
                        }
                    }
                    data[popped..].iter_mut().for_each(|s| *s = 0.0);
                    if popped > 0 {
                        cb_clock
                            .samples_played
                            .fetch_add((popped / channels as usize) as u64, Ordering::Relaxed);
                        cb_clock.mark_advanced();
                    }
                },
                move |e| {
                    eprintln!("audio stream error: {e}");
                    err_clock.mark_failed();
                },
                None,
            )
            .map_err(err)?;

        stream.play().map_err(err)?;

        Ok((
            Self {
                _stream: stream,
                clock: Arc::clone(&clock),
            },
            AudioParams {
                producer,
                clock,
                sample_rate,
                channels,
            },
        ))
    }

    pub fn position(&self) -> Duration {
        self.clock.position()
    }

    pub fn play(&self) {
        self.clock.play();
    }

    pub fn pause(&self) {
        self.clock.pause();
    }

    pub fn seek_reset(&self, target: Duration) {
        self.clock.seek_reset(target);
    }

    pub fn take_dropped(&self) -> bool {
        self.clock.take_dropped()
    }

    pub fn set_base(&self, target: Duration) {
        self.clock.set_base(target);
    }

    pub fn set_volume(&self, volume: f32) {
        self.clock.set_volume(volume);
    }

    pub fn set_speed(&self, speed: f32) {
        self.clock.set_speed(speed);
    }
}

#[cfg(test)]
pub(crate) fn detached_params(
    sample_rate: u32,
    channels: u16,
    capacity: usize,
) -> (AudioParams, ringbuf::HeapCons<f32>) {
    let (producer, consumer) = HeapRb::<f32>::new(capacity).split();
    let clock = Arc::new(AudioClock::new(sample_rate));
    (
        AudioParams {
            producer,
            clock,
            sample_rate,
            channels,
        },
        consumer,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_sample_played_counts_as_speed_samples_of_the_stream() {
        let clock = AudioClock::new(48_000);
        clock.samples_played.store(48_000, Ordering::Relaxed);
        assert_eq!(clock.position(), Duration::from_secs(1));
        clock.set_speed(2.0);
        assert_eq!(clock.position(), Duration::from_secs(2));
        clock.set_speed(0.5);
        assert_eq!(clock.position(), Duration::from_millis(500));
    }
}

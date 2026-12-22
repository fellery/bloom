//! Multi-frame stills: animated GIF, APNG, and animated WebP.
//!
//! Every frame is decoded and held, with its own delay, so stepping backward
//! costs nothing. Video goes through the `av` path instead, where holding all
//! the frames is not an option.
//!
//! Playback speed divides each frame's delay when its deadline is set, so the
//! timestamps stay in the clip's own time. Changing it rescales the time left
//! on the current frame.

use std::io::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::ImageError;

use super::image_data::ImageData;

#[derive(Debug)]
pub struct Frame {
    pub data: Arc<ImageData>,
    pub delay: Duration,
}

#[derive(Debug, Clone)]
pub struct Animation {
    frames: Arc<Vec<Frame>>,
    total_duration: Duration,
    current: usize,
    current_timestamp: Duration,
    deadline: Instant,
    looping: bool,
    ended: bool,
    speed: f64,
}

impl Animation {
    pub fn new(frames: Vec<Frame>) -> Result<Self, ImageError> {
        let first_delay = frames
            .first()
            .ok_or_else(|| ImageError::IoError(Error::other("animation has no frames")))?
            .delay;
        let total_duration = frames.iter().map(|f| f.delay).sum();
        Ok(Self {
            frames: Arc::new(frames),
            total_duration,
            current: 0,
            current_timestamp: Duration::ZERO,
            deadline: Instant::now() + first_delay,
            looping: true,
            ended: false,
            speed: 1.0,
        })
    }

    fn delay(&self, index: usize) -> Duration {
        self.frames[index].delay.div_f64(self.speed)
    }

    pub fn set_speed(&mut self, speed: f64) {
        if speed <= 0.0 || speed == self.speed {
            return;
        }
        let now = Instant::now();
        let remaining = self.deadline.saturating_duration_since(now);
        self.deadline = now + remaining.mul_f64(self.speed / speed);
        self.speed = speed;
    }

    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
        if looping {
            self.ended = false;
        }
    }

    pub fn ended(&self) -> bool {
        self.ended
    }

    pub fn current_image(&self) -> &Arc<ImageData> {
        &self.frames[self.current].data
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    pub fn time_until_next_frame(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn total_duration(&self) -> Duration {
        self.total_duration
    }

    pub fn current_timestamp(&self) -> Duration {
        self.current_timestamp
    }

    pub fn seek(&mut self, index: usize) -> Arc<ImageData> {
        let index = index.min(self.frames.len() - 1);
        self.current = index;
        self.current_timestamp = self.frames[..index].iter().map(|f| f.delay).sum();
        self.deadline = Instant::now() + self.delay(index);
        self.ended = false;
        Arc::clone(&self.frames[index].data)
    }

    pub fn resume(&mut self) {
        let now = Instant::now();
        let remaining = self.deadline.saturating_duration_since(now);
        self.deadline = now + remaining.max(self.delay(self.current));
    }

    pub fn tick(&mut self, now: Instant) -> Option<Arc<ImageData>> {
        if now < self.deadline {
            return None;
        }

        let start = self.current;
        loop {
            let next = (self.current + 1) % self.frames.len();
            if next == 0 && !self.looping {
                self.ended = true;
                return (self.current != start)
                    .then(|| Arc::clone(&self.frames[self.current].data));
            }
            self.current_timestamp += self.frames[self.current].delay;
            self.current = next;
            if self.current == 0 {
                self.current_timestamp = Duration::ZERO;
            }
            self.deadline += self.delay(self.current);
            if self.deadline > now {
                break;
            }
        }

        Some(Arc::clone(&self.frames[self.current].data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(frames: u8) -> Animation {
        let frames = (0..frames)
            .map(|i| Frame {
                data: Arc::new(ImageData::new(vec![i, 0, 0, 255], 1, 1)),
                delay: Duration::from_millis(10),
            })
            .collect();
        let mut anim = Animation::new(frames).unwrap();
        anim.set_looping(false);
        anim
    }

    #[test]
    fn a_late_tick_that_runs_into_the_end_still_shows_the_last_frame() {
        let mut anim = clip(3);
        let late = anim.deadline + Duration::from_millis(25);
        let shown = anim.tick(late).expect("the tick moved to the last frame");
        assert_eq!(shown.pixels_snapshot()[0], 2);
        assert!(anim.ended());
        assert!(anim.tick(late + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn a_tick_at_the_last_frame_ends_without_a_new_frame() {
        let mut anim = clip(2);
        let first = anim.deadline;
        assert_eq!(anim.tick(first).unwrap().pixels_snapshot()[0], 1);
        assert!(!anim.ended());
        assert!(anim.tick(anim.deadline).is_none());
        assert!(anim.ended());
        assert_eq!(anim.current_index(), 1);
    }

    #[test]
    fn speed_divides_the_frame_delays_without_moving_the_timestamps() {
        let mut anim = clip(5);
        anim.set_speed(2.0);
        anim.seek(0);
        let start = anim.deadline - Duration::from_millis(5);
        anim.tick(start + Duration::from_millis(21));
        assert_eq!(
            anim.current_index(),
            4,
            "21ms at 2x is past four 10ms frames"
        );
        assert_eq!(anim.current_timestamp(), Duration::from_millis(40));
        let before = anim.time_until_next_frame();
        anim.set_speed(0.5);
        let left = anim.time_until_next_frame();
        assert!(
            left > before * 3 && left <= before * 4,
            "going from 2x to 0.5x turned {before:?} left on the frame into {left:?}"
        );
    }
}

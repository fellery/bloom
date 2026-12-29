//! The zoom level, as a position in a fixed ladder of steps.
//!
//! Zoom in and out move between preset steps rather than multiplying by a
//! constant, so the same percentages come back every time and 100% is always
//! reachable. A value typed or fitted to the window becomes Custom, and the
//! next step in either direction snaps back onto the ladder. The ladder is wide
//! so that a fitted panorama or a fitted icon still has steps on both sides of
//! it. A value beyond either end stays put rather than snapping to the last
//! step, which would zoom the opposite way.

const STEPS: &[f32] = &[
    0.001, 0.002, 0.005, 0.01, 0.02, 0.03, 0.05, 0.10, 0.15, 0.20, 0.30, 0.40, 0.50, 0.60, 0.70,
    0.80, 0.90, 1.00, 1.25, 1.50, 1.75, 2.00, 2.50, 3.00, 3.50, 4.00, 5.00, 6.00, 7.00, 8.00, 10.0,
    12.0, 15.0, 18.0, 21.0, 25.0, 30.0, 35.0, 40.0, 50.0, 60.0, 80.0, 100.0, 125.0, 150.0, 200.0,
    250.0, 300.0, 400.0, 500.0,
];

const DEFAULT_INDEX: usize = 17;
const EPS: f32 = 1e-6;

pub fn percent_label(zoom: f32) -> String {
    let pct = zoom * 100.0;
    if pct < 0.95 {
        format!("{pct:.1}%")
    } else {
        format!("{pct:.0}%")
    }
}

enum Direction {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy)]
pub enum Scale {
    Stepped(usize),
    Custom(f32),
}

impl Default for Scale {
    fn default() -> Self {
        Self::Stepped(DEFAULT_INDEX)
    }
}

impl Scale {
    #[must_use]
    pub fn up(&mut self) -> f32 {
        let prev = self.value();
        *self = match *self {
            Scale::Custom(v) if v > STEPS[STEPS.len() - 1] => Scale::Custom(v),
            Scale::Custom(v) => Scale::Stepped(Self::snap_index(v, Direction::Up)),
            Scale::Stepped(i) => Scale::Stepped((i + 1).min(STEPS.len() - 1)),
        };
        prev
    }

    #[must_use]
    pub fn down(&mut self) -> f32 {
        let prev = self.value();
        *self = match *self {
            Scale::Custom(v) if v < STEPS[0] => Scale::Custom(v),
            Scale::Custom(v) => Scale::Stepped(Self::snap_index(v, Direction::Down)),
            Scale::Stepped(i) => Scale::Stepped(i.saturating_sub(1)),
        };
        prev
    }

    pub fn custom(&mut self, scale: f32) {
        *self = if let Some(index) = STEPS.iter().position(|&s| (s - scale).abs() < EPS) {
            Scale::Stepped(index)
        } else {
            Scale::Custom(scale)
        };
    }

    pub fn value(&self) -> f32 {
        match *self {
            Scale::Stepped(i) => STEPS[i],
            Scale::Custom(v) => v,
        }
    }

    fn snap_index(scale: f32, dir: Direction) -> usize {
        if scale.is_nan() {
            return DEFAULT_INDEX;
        }
        match STEPS.binary_search_by(|s| s.partial_cmp(&scale).unwrap()) {
            Ok(index) => index,
            Err(index) => match dir {
                Direction::Up => index.min(STEPS.len() - 1),
                Direction::Down => index.saturating_sub(1),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_ascends_and_starts_at_full_size() {
        assert!(STEPS.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(Scale::default().value(), 1.0);
    }

    #[test]
    fn a_fit_at_a_size_extreme_can_step_both_ways() {
        for fitted in [0.004, 0.008, 60.5, 135.0] {
            let mut up = Scale::Custom(fitted);
            let _ = up.up();
            assert!(up.value() > fitted, "{fitted} did not zoom in");

            let mut down = Scale::Custom(fitted);
            let _ = down.down();
            assert!(down.value() < fitted, "{fitted} did not zoom out");
        }
    }

    #[test]
    fn a_step_past_either_end_never_reverses() {
        let mut scale = Scale::Custom(2000.0);
        let _ = scale.up();
        assert_eq!(scale.value(), 2000.0);
        let _ = scale.down();
        assert_eq!(scale.value(), STEPS[STEPS.len() - 1]);

        let mut scale = Scale::Custom(0.0001);
        let _ = scale.down();
        assert_eq!(scale.value(), 0.0001);
        let _ = scale.up();
        assert_eq!(scale.value(), STEPS[0]);
    }

    #[test]
    fn a_zoom_below_one_percent_is_not_shown_as_zero() {
        assert_eq!(percent_label(0.002), "0.2%");
        assert_eq!(percent_label(0.01), "1%");
        assert_eq!(percent_label(0.437), "44%");
        assert_eq!(percent_label(35.0), "3500%");
    }
}

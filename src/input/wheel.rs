//! From what a wheel or a trackpad reports to whole lines.

/// The lines of one notch of a wheel.
const LINES_A_NOTCH: f64 = 3.0;
/// The most lines one report scrolls, whatever it says.
const MOST: f64 = 1000.0;

/// What was scrolled. Positive is towards the history: what scrolled away comes
/// back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WheelDelta {
    /// Notches of a wheel, and parts of one.
    Lines(f32),
    /// Pixels, as a trackpad reports them.
    Pixels(f64),
}

/// Adds up what is scrolled and gives it out in whole lines.
#[derive(Debug, Clone, Default)]
pub struct Wheel {
    /// The pixels scrolled that were not yet a line: less than a line, either way.
    rest: f64,
}

impl Wheel {
    /// The whole lines to scroll for `delta`, with what earlier ones left over;
    /// positive is towards the history. What is not yet a line is kept for the next
    /// call, unless that one goes the other way. Never more than 1000 lines.
    pub fn lines(&mut self, delta: WheelDelta, cell_height: u32) -> i32 {
        let height = f64::from(cell_height.max(1));
        let pixels = match delta {
            WheelDelta::Lines(notches) => f64::from(notches) * LINES_A_NOTCH * height,
            WheelDelta::Pixels(pixels) => pixels,
        };
        if pixels.is_nan() || pixels == 0.0 {
            return 0;
        }
        if (pixels > 0.0) != (self.rest > 0.0) {
            self.rest = 0.0;
        }
        let total = self.rest + pixels;
        let lines = (total / height).trunc();
        if lines.abs() >= MOST {
            return MOST.copysign(lines) as i32;
        }
        self.rest = total - lines * height;
        lines as i32
    }

    /// Forgets what was left over: the next scroll starts from nothing.
    pub fn reset(&mut self) {
        self.rest = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use WheelDelta::{Lines, Pixels};

    #[test]
    fn the_wheel_gives_whole_lines_and_keeps_the_rest() {
        let mut wheel = Wheel::default();
        // A trackpad: pixels add up to lines of 18.
        assert_eq!(wheel.lines(Pixels(10.0), 18), 0);
        assert_eq!(wheel.lines(Pixels(10.0), 18), 1);
        assert_eq!(wheel.lines(Pixels(10.0), 18), 0);
        assert_eq!(wheel.lines(Pixels(6.0), 18), 1);
        assert_eq!(wheel.lines(Pixels(90.0), 18), 5);
        assert_eq!(wheel.lines(Pixels(-17.0), 18), 0);
        assert_eq!(wheel.lines(Pixels(-1.0), 18), -1);
        // A wheel: a notch is three lines; parts of one add up.
        let mut wheel = Wheel::default();
        assert_eq!(wheel.lines(Lines(1.0), 18), 3);
        assert_eq!(wheel.lines(Lines(-2.0), 18), -6);
        assert_eq!(wheel.lines(Lines(-0.5), 18), -1);
        assert_eq!(wheel.lines(Lines(-0.5), 18), -2);
        assert_eq!(wheel.lines(Lines(0.1), 18), 0);
    }

    #[test]
    fn turning_back_forgets_what_was_left() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.lines(Pixels(17.0), 18), 0);
        assert_eq!(
            wheel.lines(Pixels(-1.0), 18),
            0,
            "17 up and 1 down are not 16 up"
        );
        assert_eq!(wheel.lines(Pixels(-17.0), 18), -1);
        // So does a reset.
        assert_eq!(wheel.lines(Pixels(17.0), 18), 0);
        wheel.reset();
        assert_eq!(wheel.lines(Pixels(1.0), 18), 0);
    }

    #[test]
    fn what_is_no_distance_scrolls_nothing_and_no_distance_is_endless() {
        let mut wheel = Wheel::default();
        for nothing in [0.0, f64::NAN] {
            assert_eq!(wheel.lines(Pixels(nothing), 18), 0);
        }
        assert_eq!(wheel.lines(Lines(f32::NAN), 18), 0);
        assert_eq!(wheel.lines(Lines(0.0), 18), 0);
        // What came before a delta that is no number is not lost.
        assert_eq!(wheel.lines(Pixels(17.0), 18), 0);
        assert_eq!(wheel.lines(Pixels(f64::NAN), 18), 0);
        assert_eq!(wheel.lines(Pixels(1.0), 18), 1);
        // One delta gives at most a thousand lines.
        assert_eq!(wheel.lines(Pixels(1e300), 18), 1000);
        assert_eq!(wheel.lines(Pixels(f64::INFINITY), 18), 1000);
        assert_eq!(wheel.lines(Pixels(f64::NEG_INFINITY), 18), -1000);
        assert_eq!(wheel.lines(Lines(f32::MAX), 18), 1000);
        assert_eq!(wheel.lines(Lines(-1e30), 18), -1000);
        assert_eq!(wheel.lines(Pixels(17.0), 18), 0);
        // A cell of no height is taken for one pixel.
        let mut wheel = Wheel::default();
        assert_eq!(wheel.lines(Pixels(5.0), 0), 5);
    }
}

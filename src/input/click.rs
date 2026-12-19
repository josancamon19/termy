//! Counting clicks: one, two, three.

use std::time::{Duration, Instant};

/// Tells a double and a triple click from single ones.
#[derive(Debug, Clone)]
pub struct Clicks {
    interval: Duration,
    last: Option<Press>,
}

#[derive(Debug, Clone, Copy)]
struct Press {
    at: (f64, f64),
    time: Instant,
    count: u8,
}

impl Clicks {
    /// `interval` is the longest time between two presses of one click: the
    /// system's double-click time.
    pub fn new(interval: Duration) -> Clicks {
        Clicks {
            interval,
            last: None,
        }
    }

    /// Counts a press of the button at `at`, in pixels: 1, then 2 and 3 for presses
    /// no further than `slack` pixels each way from the one before, each coming no
    /// later than the interval after it. A fourth starts over at 1. The slack is for
    /// the hand, which may move a little between the presses of a double click,
    /// over the edge of a cell.
    pub fn press(&mut self, at: (f64, f64), slack: f64, now: Instant) -> u8 {
        let count = match self.last {
            Some(last)
                if (last.at.0 - at.0).abs() <= slack
                    && (last.at.1 - at.1).abs() <= slack
                    && last.count < 3
                    && now
                        .checked_duration_since(last.time)
                        .is_some_and(|gap| gap <= self.interval) =>
            {
                last.count + 1
            }
            _ => 1,
        };
        self.last = Some(Press {
            at,
            time: now,
            count,
        });
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(500);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A press in the middle of a cell of 10 by 20 pixels, with a slack of 4.
    fn on(clicks: &mut Clicks, row: u32, col: u32, now: Instant) -> u8 {
        clicks.press(
            (f64::from(col) * 10.0 + 5.0, f64::from(row) * 20.0 + 10.0),
            4.0,
            now,
        )
    }

    #[test]
    fn clicks_count_to_three_on_one_cell_in_time() {
        let start = Instant::now();
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(on(&mut clicks, 3, 7, start), 1);
        assert_eq!(on(&mut clicks, 3, 7, start + ms(100)), 2);
        assert_eq!(on(&mut clicks, 3, 7, start + ms(200)), 3);
        // A fourth starts over.
        assert_eq!(on(&mut clicks, 3, 7, start + ms(300)), 1);
        assert_eq!(on(&mut clicks, 3, 7, start + ms(400)), 2);
        // Each press is timed from the one before it, to the very end of the interval.
        assert_eq!(on(&mut clicks, 3, 7, start + ms(900)), 3);
        assert_eq!(on(&mut clicks, 3, 7, start + ms(1400)), 1);
        assert_eq!(on(&mut clicks, 3, 7, start + ms(1901)), 1, "too late");
        // Another cell is another click.
        assert_eq!(on(&mut clicks, 3, 8, start + ms(1950)), 1);
        assert_eq!(on(&mut clicks, 4, 8, start + ms(2000)), 1);
        assert_eq!(on(&mut clicks, 4, 8, start + ms(2050)), 2);
        assert_eq!(on(&mut clicks, 3, 8, start + ms(2100)), 1);
    }

    #[test]
    fn a_press_a_little_away_is_of_the_same_click() {
        let now = Instant::now();
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(clicks.press((100.0, 50.0), 4.0, now), 1);
        assert_eq!(clicks.press((104.0, 46.0), 4.0, now + ms(50)), 2);
        assert_eq!(clicks.press((100.0, 50.0), 4.0, now + ms(100)), 3);
        // Each press is measured from the one before.
        assert_eq!(clicks.press((104.0, 50.0), 4.0, now + ms(150)), 1);
        assert_eq!(clicks.press((108.0, 50.0), 4.0, now + ms(200)), 2);
        // Further, either way, is another click.
        assert_eq!(clicks.press((112.5, 50.0), 4.0, now + ms(250)), 1);
        assert_eq!(clicks.press((112.5, 54.5), 4.0, now + ms(300)), 1);
        // No slack: the very same place.
        assert_eq!(clicks.press((112.5, 54.5), 0.0, now + ms(350)), 2);
        assert_eq!(clicks.press((112.5, 54.0), 0.0, now + ms(400)), 1);
    }

    #[test]
    fn a_clock_that_does_not_move_or_an_interval_of_nothing_still_counts() {
        let now = Instant::now();
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(on(&mut clicks, 0, 0, now), 1);
        assert_eq!(on(&mut clicks, 0, 0, now), 2);
        assert_eq!(on(&mut clicks, 0, 0, now), 3);
        assert_eq!(on(&mut clicks, 0, 0, now), 1);
        // A press said to be before the last one is not within its interval.
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(on(&mut clicks, 0, 0, now + ms(100)), 1);
        assert_eq!(on(&mut clicks, 0, 0, now), 1);
        let mut never = Clicks::new(Duration::ZERO);
        assert_eq!(on(&mut never, 0, 0, now), 1);
        assert_eq!(on(&mut never, 0, 0, now + ms(1)), 1);
    }
}

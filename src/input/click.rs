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
    row: usize,
    col: usize,
    at: Instant,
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

    /// Counts a press of the button on a cell: 1, then 2 and 3 for presses on the
    /// same cell that each come no later than the interval after the one before.
    /// A fourth starts over at 1.
    pub fn press(&mut self, row: usize, col: usize, now: Instant) -> u8 {
        let count = match self.last {
            Some(last)
                if (last.row, last.col) == (row, col)
                    && last.count < 3
                    && now
                        .checked_duration_since(last.at)
                        .is_some_and(|gap| gap <= self.interval) =>
            {
                last.count + 1
            }
            _ => 1,
        };
        self.last = Some(Press {
            row,
            col,
            at: now,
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

    #[test]
    fn clicks_count_to_three_on_one_cell_in_time() {
        let start = Instant::now();
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(clicks.press(3, 7, start), 1);
        assert_eq!(clicks.press(3, 7, start + ms(100)), 2);
        assert_eq!(clicks.press(3, 7, start + ms(200)), 3);
        // A fourth starts over.
        assert_eq!(clicks.press(3, 7, start + ms(300)), 1);
        assert_eq!(clicks.press(3, 7, start + ms(400)), 2);
        // Each press is timed from the one before it, to the very end of the interval.
        assert_eq!(clicks.press(3, 7, start + ms(900)), 3);
        assert_eq!(clicks.press(3, 7, start + ms(1400)), 1);
        assert_eq!(clicks.press(3, 7, start + ms(1901)), 1, "too late");
        // Another cell is another click.
        assert_eq!(clicks.press(3, 8, start + ms(1950)), 1);
        assert_eq!(clicks.press(4, 8, start + ms(2000)), 1);
        assert_eq!(clicks.press(4, 8, start + ms(2050)), 2);
        assert_eq!(clicks.press(3, 8, start + ms(2100)), 1);
    }

    #[test]
    fn a_clock_that_does_not_move_or_an_interval_of_nothing_still_counts() {
        let now = Instant::now();
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(clicks.press(0, 0, now), 1);
        assert_eq!(clicks.press(0, 0, now), 2);
        assert_eq!(clicks.press(0, 0, now), 3);
        assert_eq!(clicks.press(0, 0, now), 1);
        // A press said to be before the last one is not within its interval.
        let mut clicks = Clicks::new(INTERVAL);
        assert_eq!(clicks.press(0, 0, now + ms(100)), 1);
        assert_eq!(clicks.press(0, 0, now), 1);
        let mut never = Clicks::new(Duration::ZERO);
        assert_eq!(never.press(0, 0, now), 1);
        assert_eq!(never.press(0, 0, now + ms(1)), 1);
    }
}

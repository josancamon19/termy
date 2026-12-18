//! Where things are in a window: the grid of cells inside its padding.
//!
//! The renderer draws by these numbers and the app finds the pointer by them, so a
//! click lands on the cell that is seen under it.

use crate::session::{Side, ViewPoint};

/// The most columns and rows a window is given, whatever its size.
const MOST: (u16, u16) = (2000, 1000);
/// The fewest: a program must be able to print something.
const FEWEST: (u16, u16) = (2, 1);

/// The measures of a window's grid, in pixels: the cell, and the empty space left
/// and right of the cells and above and below them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub cell: (u32, u32),
    pub padding: (u32, u32),
}

impl Geometry {
    /// The size of the picture of `cols` by `rows` cells: at least one pixel each
    /// way.
    pub fn size_for(&self, cols: usize, rows: usize) -> (u32, u32) {
        let side = |cells: usize, size: u32, padding: u32| {
            let cells = u64::try_from(cells).unwrap_or(u64::MAX);
            let pixels = cells
                .saturating_mul(size.into())
                .saturating_add(2 * u64::from(padding));
            u32::try_from(pixels).unwrap_or(u32::MAX).max(1)
        };
        (
            side(cols, self.cell.0, self.padding.0),
            side(rows, self.cell.1, self.padding.1),
        )
    }

    /// The columns and rows that fit a window of this size: whole cells only, at
    /// least 2 by 1 and at most 2000 by 1000.
    pub fn grid_for(&self, width: u32, height: u32) -> (u16, u16) {
        let fit = |pixels: u32, size: u32, padding: u32, fewest: u16, most: u16| {
            let cells = pixels.saturating_sub(padding.saturating_mul(2)) / size.max(1);
            u16::try_from(cells).unwrap_or(u16::MAX).clamp(fewest, most)
        };
        (
            fit(width, self.cell.0, self.padding.0, FEWEST.0, MOST.0),
            fit(height, self.cell.1, self.padding.1, FEWEST.1, MOST.1),
        )
    }

    /// The cell under a point of the window, and the half of the cell the point is
    /// in. A point outside the grid is taken for the nearest cell: left of the
    /// first column is its left half, right of the last is its right half.
    pub fn cell_at(&self, x: f64, y: f64, cols: usize, rows: usize) -> (ViewPoint, Side) {
        let (col, side) = along(x, self.padding.0, self.cell.0, cols);
        let (row, _) = along(y, self.padding.1, self.cell.1, rows);
        (ViewPoint { row, col }, side)
    }

    /// Whether a point is above the grid (-1), below it (1) or neither (0).
    pub fn above_or_below(&self, y: f64, rows: usize) -> i32 {
        let top = f64::from(self.padding.1);
        // More rows than fit an f64 exactly are more than any screen has.
        let bottom = top + rows as f64 * f64::from(self.cell.1);
        if y < top {
            -1
        } else if y >= bottom {
            1
        } else {
            0
        }
    }

    /// Where a cell is drawn: left, top, width and height.
    pub fn cell_rect(&self, at: ViewPoint) -> (u32, u32, u32, u32) {
        let edge = |index: usize, size: u32, padding: u32| {
            let index = u64::try_from(index).unwrap_or(u64::MAX);
            let pixels = index
                .saturating_mul(size.into())
                .saturating_add(padding.into());
            u32::try_from(pixels).unwrap_or(u32::MAX)
        };
        (
            edge(at.col, self.cell.0, self.padding.0),
            edge(at.row, self.cell.1, self.padding.1),
            self.cell.0,
            self.cell.1,
        )
    }
}

/// The cell a coordinate falls in along one axis, of `count` cells of `size` pixels
/// that begin `padding` pixels in, and the half of that cell.
fn along(at: f64, padding: u32, size: u32, count: usize) -> (usize, Side) {
    let last = count.saturating_sub(1);
    // A coordinate that is no number is the window's own edge.
    let from_grid = if at.is_nan() { 0.0 } else { at } - f64::from(padding);
    if from_grid < 0.0 {
        return (0, Side::Left);
    }
    let size = f64::from(size.max(1));
    // The cast saturates: a point far away is in the last cell.
    let index = (from_grid / size).floor() as usize;
    if index > last {
        return (last, Side::Right);
    }
    let within = from_grid - index as f64 * size;
    let side = if within < size / 2.0 {
        Side::Left
    } else {
        Side::Right
    };
    (index, side)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fira Code Light 14 with the default padding, at one and at two pixels a point.
    const ONE: Geometry = Geometry {
        cell: (9, 18),
        padding: (12, 10),
    };
    const TWO: Geometry = Geometry {
        cell: (18, 35),
        padding: (24, 20),
    };

    fn point(row: usize, col: usize) -> ViewPoint {
        ViewPoint { row, col }
    }

    #[test]
    fn a_grid_fits_its_window_and_a_window_its_grid() {
        assert_eq!(ONE.size_for(120, 36), (1104, 668));
        assert_eq!(ONE.size_for(100, 30), (924, 560));
        assert_eq!(TWO.size_for(100, 30), (1848, 1090));
        for geometry in [ONE, TWO] {
            let (cell_width, cell_height) = geometry.cell;
            for cols in 2..=300u16 {
                for rows in 1..=100u16 {
                    let (width, height) = geometry.size_for(cols.into(), rows.into());
                    assert_eq!(geometry.grid_for(width, height), (cols, rows));
                    // Up to a pixel short of one more cell each way is the same grid.
                    assert_eq!(
                        geometry.grid_for(width + cell_width - 1, height + cell_height - 1),
                        (cols, rows)
                    );
                    assert_eq!(
                        geometry.grid_for(width + cell_width, height + cell_height),
                        (cols + 1, rows + 1)
                    );
                    // One pixel less is one column or row less, down to the least.
                    assert_eq!(
                        geometry.grid_for(width - 1, height - 1),
                        ((cols - 1).max(2), (rows - 1).max(1))
                    );
                }
            }
        }
    }

    #[test]
    fn a_window_too_small_for_a_cell_still_has_a_grid() {
        for geometry in [ONE, TWO] {
            assert_eq!(geometry.grid_for(0, 0), (2, 1));
            assert_eq!(geometry.grid_for(5, 5), (2, 1));
            assert_eq!(geometry.grid_for(1, u32::MAX), (2, 1000));
            assert_eq!(geometry.grid_for(u32::MAX, 1), (2000, 1));
            assert_eq!(geometry.grid_for(u32::MAX, u32::MAX), (2000, 1000));
        }
        // Cells of no size, or padding beyond any window, divide and subtract safely.
        let nothing = Geometry {
            cell: (0, 0),
            padding: (u32::MAX, u32::MAX),
        };
        assert_eq!(nothing.grid_for(800, 600), (2, 1));
        let flat = Geometry {
            cell: (0, 0),
            padding: (0, 0),
        };
        let (cols, rows) = flat.grid_for(800, 600);
        assert!((2..=2000).contains(&cols) && (1..=1000).contains(&rows));
        assert_eq!(flat.cell_at(10.0, 10.0, 80, 24).0, point(10, 10));
        // A size that no window has does not overflow.
        let huge = Geometry {
            cell: (u32::MAX, u32::MAX),
            padding: (u32::MAX, u32::MAX),
        };
        assert_eq!(huge.size_for(usize::MAX, usize::MAX), (u32::MAX, u32::MAX));
        assert_eq!(huge.cell_rect(point(usize::MAX, usize::MAX)).0, u32::MAX);
    }

    #[test]
    fn a_point_is_in_the_cell_under_it() {
        use Side::{Left, Right};
        // 80 x 24 cells: the grid is 720 x 432 pixels from (12, 10).
        let at = |x: f64, y: f64| ONE.cell_at(x, y, 80, 24);
        // The first cell, and its halves.
        assert_eq!(at(12.0, 10.0), (point(0, 0), Left));
        assert_eq!(at(16.4, 27.9), (point(0, 0), Left));
        assert_eq!(at(16.5, 10.0), (point(0, 0), Right));
        assert_eq!(at(20.9, 27.9), (point(0, 0), Right));
        assert_eq!(at(21.0, 28.0), (point(1, 1), Left));
        // The last cell.
        assert_eq!(at(723.0, 441.9), (point(23, 79), Left));
        assert_eq!(at(731.9, 441.9), (point(23, 79), Right));
        // In the padding and outside the window, on each of the four sides.
        assert_eq!(at(0.0, 0.0), (point(0, 0), Left));
        assert_eq!(at(11.9, 100.0), (point(5, 0), Left));
        assert_eq!(at(-500.0, 100.0), (point(5, 0), Left));
        assert_eq!(at(732.0, 100.0), (point(5, 79), Right));
        assert_eq!(at(1e12, 100.0), (point(5, 79), Right));
        assert_eq!(at(100.0, 9.9), (point(0, 9), Right));
        assert_eq!(at(100.0, -500.0), (point(0, 9), Right));
        assert_eq!(at(100.0, 442.0), (point(23, 9), Right));
        assert_eq!(at(100.0, 1e12), (point(23, 9), Right));
        assert_eq!(at(-1.0, -1.0), (point(0, 0), Left));
        assert_eq!(at(1e12, 1e12), (point(23, 79), Right));
        // Not a place at all.
        assert_eq!(at(f64::NAN, f64::NAN), (point(0, 0), Left));
        assert_eq!(
            at(f64::NEG_INFINITY, f64::NEG_INFINITY),
            (point(0, 0), Left)
        );
        assert_eq!(at(f64::INFINITY, f64::INFINITY), (point(23, 79), Right));
        // A grid of nothing has no cell to be in; the answer is still a point.
        assert_eq!(ONE.cell_at(100.0, 100.0, 0, 0).0, point(0, 0));
        assert_eq!(ONE.cell_at(100.0, 100.0, 1, 1), (point(0, 0), Right));
    }

    #[test]
    fn above_and_below_the_grid_are_told_apart() {
        assert_eq!(ONE.above_or_below(9.9, 24), -1);
        assert_eq!(ONE.above_or_below(-100.0, 24), -1);
        assert_eq!(ONE.above_or_below(10.0, 24), 0);
        assert_eq!(ONE.above_or_below(441.9, 24), 0);
        assert_eq!(ONE.above_or_below(442.0, 24), 1);
        assert_eq!(ONE.above_or_below(1e12, 24), 1);
        assert_eq!(ONE.above_or_below(f64::NAN, 24), 0);
        assert_eq!(ONE.above_or_below(f64::NEG_INFINITY, 24), -1);
        assert_eq!(ONE.above_or_below(f64::INFINITY, 24), 1);
    }

    #[test]
    fn a_cell_has_its_rect() {
        assert_eq!(ONE.cell_rect(point(0, 0)), (12, 10, 9, 18));
        assert_eq!(ONE.cell_rect(point(2, 4)), (48, 46, 9, 18));
        assert_eq!(
            TWO.cell_rect(point(29, 99)),
            (24 + 99 * 18, 20 + 29 * 35, 18, 35)
        );
        // Every pixel of a rect is in its cell.
        for (row, col) in [(0, 0), (2, 4), (23, 79)] {
            let (x, y, width, height) = ONE.cell_rect(point(row, col));
            for (dx, dy) in [
                (0, 0),
                (width - 1, 0),
                (0, height - 1),
                (width - 1, height - 1),
            ] {
                let found = ONE.cell_at(f64::from(x + dx) + 0.5, f64::from(y + dy) + 0.5, 80, 24);
                assert_eq!(found.0, point(row, col));
            }
        }
    }
}

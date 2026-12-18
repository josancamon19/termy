//! Where pictures go inside a square texture.

/// Hands out room in a square of pixels, shelf by shelf: rectangles go left to right
/// on a shelf, which is as tall as its tallest rectangle, and a rectangle too wide for
/// what is left of it starts the next shelf below. Rectangles touch: nothing is left
/// between them, as the pictures are read back pixel for pixel.
#[derive(Debug, Clone)]
pub struct Atlas {
    size: u32,
    /// The top of the current shelf, and its height so far.
    shelf: u32,
    height: u32,
    /// Where the free part of the current shelf begins.
    used: u32,
}

impl Atlas {
    /// An empty square of `size` by `size` pixels.
    pub fn new(size: u32) -> Atlas {
        Atlas {
            size,
            shelf: 0,
            height: 0,
            used: 0,
        }
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    /// The top left corner of a free rectangle of that size, which is then taken, or
    /// `None` when there is no room for it. A rectangle without pixels needs no room.
    pub fn place(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        if width == 0 || height == 0 {
            return Some((0, 0));
        }
        if width > self.size {
            return None;
        }
        if width <= self.size - self.used {
            if height > self.size - self.shelf {
                return None;
            }
            let corner = (self.used, self.shelf);
            self.used += width;
            self.height = self.height.max(height);
            return Some(corner);
        }
        // `shelf + height` is at most `size`: a shelf only grows within the square.
        let below = self.shelf + self.height;
        if height > self.size - below {
            return None;
        }
        self.shelf = below;
        self.height = height;
        self.used = width;
        Some((0, below))
    }

    /// Makes all of the square free again.
    pub fn clear(&mut self) {
        *self = Atlas::new(self.size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_go_left_to_right_then_onto_a_new_shelf() {
        let mut atlas = Atlas::new(20);
        assert_eq!(atlas.place(9, 18), Some((0, 0)));
        assert_eq!(atlas.place(9, 10), Some((9, 0)));
        // 2 px are left on the first shelf: not enough.
        assert_eq!(atlas.place(9, 2), Some((0, 18)));
        assert_eq!(atlas.place(11, 2), Some((9, 18)));
        // The second shelf is 2 high and full, and there is no room below it.
        assert_eq!(atlas.place(1, 1), None);
    }

    #[test]
    fn a_shelf_grows_to_its_tallest_rectangle() {
        let mut atlas = Atlas::new(20);
        assert_eq!(atlas.place(5, 3), Some((0, 0)));
        assert_eq!(atlas.place(5, 12), Some((5, 0)));
        assert_eq!(atlas.place(5, 4), Some((10, 0)));
        assert_eq!(atlas.place(10, 1), Some((0, 12)), "below the tallest one");
    }

    #[test]
    fn nothing_overlaps_and_nothing_sticks_out() {
        let mut atlas = Atlas::new(64);
        let mut placed: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut seed = 7u32;
        for _ in 0..400 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let (w, h) = (1 + (seed >> 16) % 12, 1 + (seed >> 8) % 12);
            if let Some((x, y)) = atlas.place(w, h) {
                assert!(x + w <= 64 && y + h <= 64);
                for &(ox, oy, ow, oh) in &placed {
                    assert!(x + w <= ox || ox + ow <= x || y + h <= oy || oy + oh <= y);
                }
                placed.push((x, y, w, h));
            }
        }
        assert!(placed.len() > 50);
    }

    #[test]
    fn what_cannot_fit_is_refused_and_takes_no_room() {
        let mut atlas = Atlas::new(16);
        assert_eq!(atlas.place(17, 1), None);
        assert_eq!(atlas.place(1, 17), None);
        assert_eq!(atlas.place(u32::MAX, u32::MAX), None);
        assert_eq!(atlas.place(16, 16), Some((0, 0)));
        assert_eq!(atlas.place(1, 1), None);
    }

    #[test]
    fn a_rectangle_too_tall_for_what_is_left_takes_no_room() {
        let mut atlas = Atlas::new(16);
        assert_eq!(atlas.place(4, 10), Some((0, 0)));
        // Too wide for the rest of the shelf and too tall for the room below it.
        assert_eq!(atlas.place(14, 7), None);
        assert_eq!(atlas.place(12, 10), Some((4, 0)), "the shelf is as it was");
        // Narrow enough for the rest of the next shelf, and too tall for it.
        assert_eq!(atlas.place(4, 4), Some((0, 10)));
        assert_eq!(atlas.place(4, 7), None);
        assert_eq!(atlas.place(4, 6), Some((4, 10)), "the shelf is as it was");
    }

    #[test]
    fn an_empty_rectangle_needs_no_room() {
        let mut atlas = Atlas::new(4);
        assert_eq!(atlas.place(4, 4), Some((0, 0)));
        assert!(atlas.place(0, 0).is_some());
        assert!(atlas.place(0, 3).is_some());
        assert!(atlas.place(9, 0).is_some());
    }

    #[test]
    fn a_cleared_atlas_is_empty_again() {
        let mut atlas = Atlas::new(8);
        assert_eq!(atlas.place(8, 3), Some((0, 0)));
        assert_eq!(atlas.place(8, 5), Some((0, 3)));
        atlas.clear();
        assert_eq!(atlas.size(), 8);
        assert_eq!(atlas.place(4, 2), Some((0, 0)));
        assert_eq!(
            atlas.place(8, 2),
            Some((0, 2)),
            "the old shelf's height is forgotten"
        );
        atlas.clear();
        assert_eq!(atlas.place(8, 8), Some((0, 0)));
    }
}

//! Box drawing, block elements and Powerline shapes, drawn without a font: lines that
//! leave a cell arrive in the next one at the same pixels, at any size.

use std::ops::Range;

/// Whether Termy draws `c` itself: box drawing, block elements and the four Powerline
/// arrows.
pub fn draws(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}' | '\u{e0b0}'..='\u{e0b3}')
}

/// How much of each pixel `c` covers in a cell of `width` by `height` pixels: one byte a
/// pixel, row after row from the top. `stroke` is the thickness of a light line. `None`
/// for a character Termy does not draw itself.
pub fn sprite(c: char, width: u32, height: u32, stroke: u32) -> Option<Vec<u8>> {
    if !draws(c) {
        return None;
    }
    let mut canvas = Canvas {
        w: width,
        h: height,
        stroke: stroke.max(1),
        mask: vec![0; width as usize * height as usize],
    };
    if width > 0 && height > 0 {
        match c {
            '\u{2500}'..='\u{257f}' => canvas.box_drawing(c),
            '\u{2580}'..='\u{259f}' => canvas.block(c),
            _ => canvas.powerline(c),
        }
    }
    Some(canvas.mask)
}

/// One of the four lines a box drawing character sends from its middle to an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arm {
    None,
    Light,
    Heavy,
    Double,
}

/// The arms of the box drawing characters, eight characters a row and four letters a
/// character: up, right, down, left; `-` none, `l` light, `h` heavy, `d` double. Dots
/// stand for the characters that are not made of arms: dashes, round corners, diagonals.
const ARMS: [&[u8; 32]; 16] = [
    b"-l-l-h-hl-l-h-h-................", // U+2500 ─━│┃┄┅┆┇
    b"................-ll--hl--lh--hh-", // U+2508 ┈┉┊┋┌┍┎┏
    b"--ll--lh--hl--hhll--lh--hl--hh--", // U+2510 ┐┑┒┓└┕┖┗
    b"l--ll--hh--lh--hlll-lhl-hll-llh-", // U+2518 ┘┙┚┛├┝┞┟
    b"hlh-hhl-lhh-hhh-l-lll-lhh-lll-hl", // U+2520 ┠┡┢┣┤┥┦┧
    b"h-hlh-lhl-hhh-hh-lll-llh-hll-hlh", // U+2528 ┨┩┪┫┬┭┮┯
    b"-lhl-lhh-hhl-hhhll-lll-hlh-llh-h", // U+2530 ┰┱┲┳┴┵┶┷
    b"hl-lhl-hhh-lhh-hlllllllhlhlllhlh", // U+2538 ┸┹┺┻┼┽┾┿
    b"hlllllhlhlhlhllhhhllllhhlhhlhhlh", // U+2540 ╀╁╂╃╄╅╆╇
    b"lhhhhlhhhhhlhhhh................", // U+2548 ╈╉╊╋╌╍╎╏
    b"-d-dd-d--dl--ld--dd---ld--dl--dd", // U+2550 ═║╒╓╔╕╖╗
    b"ld--dl--dd--l--dd--ld--dldl-dld-", // U+2558 ╘╙╚╛╜╝╞╟
    b"ddd-l-ldd-dld-dd-dld-ldl-dddld-d", // U+2560 ╠╡╢╣╤╥╦╧
    b"dl-ldd-dldlddldldddd............", // U+2568 ╨╩╪╫╬╭╮╯
    b"................---ll----l----l-", // U+2570 ╰╱╲╳╴╵╶╷
    b"---hh----h----h--h-ll-h--l-hh-l-", // U+2578 ╸╹╺╻╼╽╾╿
];

/// The arms of a box drawing character, `None` for one that is not made of arms.
fn arms(c: char) -> Option<[Arm; 4]> {
    let index = (c as usize).checked_sub(0x2500)?;
    let letters = ARMS.get(index / 8)?[index % 8 * 4..][..4].iter();
    let mut arms = [Arm::None; 4];
    for (arm, letter) in arms.iter_mut().zip(letters) {
        *arm = match letter {
            b'-' => Arm::None,
            b'l' => Arm::Light,
            b'h' => Arm::Heavy,
            b'd' => Arm::Double,
            _ => return None,
        };
    }
    Some(arms)
}

/// Where a line of `thickness` pixels through the middle of `size` pixels lies. The
/// same for every character, so that the lines of neighbouring cells meet.
fn centred(size: u32, thickness: u32) -> Range<u32> {
    let thickness = thickness.min(size);
    let start = (size - thickness) / 2;
    start..start + thickness
}

/// Where `eighths` eighths of `size` pixels end. Every block element is cut at these
/// places, counted from the left and from the top, so that blocks that belong together
/// fit together.
fn edge(eighths: u32, size: u32) -> u32 {
    ((u64::from(eighths) * u64::from(size) + 4) / 8) as u32
}

struct Canvas {
    w: u32,
    h: u32,
    /// The thickness of a light line, at least 1.
    stroke: u32,
    mask: Vec<u8>,
}

impl Canvas {
    /// Sets the pixels of a rectangle; what lies outside the cell is left out.
    fn fill(&mut self, xs: Range<u32>, ys: Range<u32>, value: u8) {
        let width = self.w as usize;
        let xs = xs.start.min(self.w) as usize..xs.end.min(self.w) as usize;
        if xs.start >= xs.end {
            return;
        }
        for y in ys.start.min(self.h) as usize..ys.end.min(self.h) as usize {
            self.mask[y * width..][xs.clone()].fill(value);
        }
    }

    /// Gives every pixel at least the share `coverage` says its middle has, from 0 to 1.
    fn shade(&mut self, coverage: impl Fn(f32, f32) -> f32) {
        let width = self.w as usize;
        for (index, pixel) in self.mask.iter_mut().enumerate() {
            let (x, y) = (index % width, index / width);
            let share = coverage(x as f32 + 0.5, y as f32 + 0.5);
            *pixel = (*pixel).max((share * 255.0).round() as u8);
        }
    }

    /// The thickness of a line that is not straight, at most the cell.
    fn pen(&self) -> f32 {
        self.stroke.min(self.w).min(self.h) as f32
    }

    /// The pixels an arm takes across its direction, in a cell `size` pixels across.
    /// For a double arm: both lines and the gap between them.
    fn across(&self, arm: Arm, size: u32) -> Range<u32> {
        let strokes = match arm {
            Arm::None | Arm::Light => 1,
            Arm::Heavy => 2,
            Arm::Double => 3,
        };
        centred(size, self.stroke.saturating_mul(strokes))
    }

    /// The pixels two opposite arms take across their direction together.
    fn both(&self, a: Arm, b: Arm, size: u32) -> Range<u32> {
        let (a, b) = (self.across(a, size), self.across(b, size));
        a.start.min(b.start)..a.end.max(b.end)
    }

    /// The two lines of a double arm across its direction, and the gap between them.
    fn rails(&self, size: u32) -> (Range<u32>, Range<u32>, Range<u32>) {
        let all = self.across(Arm::Double, size);
        let line = self.stroke.min(all.end - all.start);
        let (first, second) = (all.start + line, all.end - line);
        (all.start..first, first..second, second..all.end)
    }

    fn box_drawing(&mut self, c: char) {
        if let Some(arms) = arms(c) {
            return self.arms(arms);
        }
        match c {
            '┄' | '┅' | '┆' | '┇' => self.dashes(3, c),
            '┈' | '┉' | '┊' | '┋' => self.dashes(4, c),
            '╌' | '╍' | '╎' | '╏' => self.dashes(2, c),
            '╭' => self.round_corner(true, true),
            '╮' => self.round_corner(false, true),
            '╯' => self.round_corner(false, false),
            '╰' => self.round_corner(true, false),
            '╱' => self.diagonal(true),
            '╲' => self.diagonal(false),
            '╳' => {
                self.diagonal(true);
                self.diagonal(false);
            }
            _ => {}
        }
    }

    /// Lines from the edges to the middle, where they overlap.
    fn arms(&mut self, [up, right, down, left]: [Arm; 4]) {
        let (w, h) = (self.w, self.h);
        // The middle: the columns the vertical arms take and the rows the horizontal
        // ones take. Every arm runs through it to its far side.
        let (xs, ys) = (self.both(up, down, w), self.both(left, right, h));
        let (left_rail, gap_x, right_rail) = self.rails(w);
        let (top_rail, gap_y, bottom_rail) = self.rails(h);
        let double = |arm: Arm| arm == Arm::Double;
        let (double_x, double_y) = (double(up) || double(down), double(left) || double(right));

        // Double arms first, as bars as thick as both lines and the gap.
        let (wide_x, wide_y) = (self.across(Arm::Double, w), self.across(Arm::Double, h));
        if double(up) {
            self.fill(wide_x.clone(), 0..ys.end, 255);
        }
        if double(down) {
            self.fill(wide_x.clone(), ys.start..h, 255);
        }
        if double(left) {
            self.fill(0..xs.end, wide_y.clone(), 255);
        }
        if double(right) {
            self.fill(xs.start..w, wide_y.clone(), 255);
        }
        // Then the gaps are taken out. Where two double lines meet their gaps join, so
        // that the lines turn the corner side by side without crossing.
        if double(up) {
            let end = if double_y { gap_y.end } else { ys.end };
            self.fill(gap_x.clone(), 0..end, 0);
        }
        if double(down) {
            let start = if double_y { gap_y.start } else { ys.start };
            self.fill(gap_x.clone(), start..h, 0);
        }
        if double(left) {
            let end = if double_x { gap_x.end } else { xs.end };
            self.fill(0..end, gap_y.clone(), 0);
        }
        if double(right) {
            let start = if double_x { gap_x.start } else { xs.start };
            self.fill(start..w, gap_y.clone(), 0);
        }

        // Light and heavy arms. One that meets a double line running past stops at the
        // nearer of its two lines, unless it goes on at the other side.
        let single = |arm: Arm| matches!(arm, Arm::Light | Arm::Heavy);
        let (past_x, past_y) = (double(up) && double(down), double(left) && double(right));
        if single(up) {
            let stops = past_y && down == Arm::None;
            let end = if stops { top_rail.end } else { ys.end };
            self.fill(self.across(up, w), 0..end, 255);
        }
        if single(down) {
            let stops = past_y && up == Arm::None;
            let start = if stops { bottom_rail.start } else { ys.start };
            self.fill(self.across(down, w), start..h, 255);
        }
        if single(left) {
            let stops = past_x && right == Arm::None;
            let end = if stops { left_rail.end } else { xs.end };
            self.fill(0..end, self.across(left, h), 255);
        }
        if single(right) {
            let stops = past_x && left == Arm::None;
            let start = if stops { right_rail.start } else { xs.start };
            self.fill(start..w, self.across(right, h), 255);
        }
    }

    /// A line of `count` dashes. It starts with a dash and ends with a gap, so that a
    /// run of these characters is dashed evenly.
    fn dashes(&mut self, count: u32, c: char) {
        // In each family of four: light and heavy, lying then standing.
        let arm = if c as u32 % 2 == 0 {
            Arm::Light
        } else {
            Arm::Heavy
        };
        let standing = matches!(c, '┆' | '┇' | '┊' | '┋' | '╎' | '╏');
        let (length, across) = if standing {
            (self.h, self.across(arm, self.w))
        } else {
            (self.w, self.across(arm, self.h))
        };
        let part = |index: u32| (u64::from(index) * u64::from(length) / u64::from(count)) as u32;
        for index in 0..count {
            let (start, end) = (part(index), part(index + 1));
            // In a cell too small for it the gap gives way first.
            let dash = start..end - self.stroke.min((end - start) / 2);
            if standing {
                self.fill(across.clone(), dash, 255);
            } else {
                self.fill(dash, across.clone(), 255);
            }
        }
    }

    /// A corner with a round bend: a quarter circle as large as the cell allows, and a
    /// straight piece where the cell is longer than the circle. `right` and `down` say
    /// which two edges it joins.
    fn round_corner(&mut self, right: bool, down: bool) {
        let (column, row) = (centred(self.w, self.stroke), centred(self.h, self.stroke));
        // The middles of the two lines the bend joins.
        let x = (column.start + column.end) as f32 / 2.0;
        let y = (row.start + row.end) as f32 / 2.0;
        let room_x = if right { self.w as f32 - x } else { x };
        let room_y = if down { self.h as f32 - y } else { y };
        let radius = room_x.min(room_y);
        let reach = self.pen() / 2.0 + 0.5;
        self.shade(|px, py| {
            // Seen so that the bend goes from below to the right: the standing line
            // is at 0 across and the lying one at 0 down, the circle's middle at
            // `radius` both ways.
            let across = if right { px - x } else { x - px };
            let along = if down { py - y } else { y - py };
            let distance = match (across <= radius, along <= radius) {
                (true, true) => ((across - radius).hypot(along - radius) - radius).abs(),
                (true, false) => across.abs(),
                (false, true) => along.abs(),
                (false, false) => across.min(along),
            };
            (reach - distance).clamp(0.0, 1.0)
        });
    }

    /// A line from corner to corner, `rising` to the upper right.
    fn diagonal(&mut self, rising: bool) {
        let (w, h) = (self.w as f32, self.h as f32);
        let (length, reach) = (w.hypot(h), self.pen() / 2.0 + 0.5);
        self.shade(|px, py| {
            let off = if rising {
                h * px + w * py - w * h
            } else {
                h * px - w * py
            };
            (reach - off.abs() / length).clamp(0.0, 1.0)
        });
    }

    fn block(&mut self, c: char) {
        let (w, h) = (self.w, self.h);
        let (x, y) = (
            |eighths: u32| edge(eighths, w),
            |eighths: u32| edge(eighths, h),
        );
        match c as u32 {
            0x2580 => self.fill(0..w, 0..y(4), 255),
            // The lower eighth up to the full block.
            code @ 0x2581..=0x2588 => self.fill(0..w, y(0x2588 - code)..h, 255),
            // The left seven eighths down to the left eighth.
            code @ 0x2589..=0x258f => self.fill(0..x(0x2590 - code), 0..h, 255),
            0x2590 => self.fill(x(4)..w, 0..h, 255),
            0x2591 => self.fill(0..w, 0..h, 64),
            0x2592 => self.fill(0..w, 0..h, 128),
            0x2593 => self.fill(0..w, 0..h, 191),
            0x2594 => self.fill(0..w, 0..y(1), 255),
            0x2595 => self.fill(x(7)..w, 0..h, 255),
            code => {
                // Quarters: upper left, upper right, lower left, lower right.
                let quarters: [bool; 4] = match code {
                    0x2596 => [false, false, true, false],
                    0x2597 => [false, false, false, true],
                    0x2598 => [true, false, false, false],
                    0x2599 => [true, false, true, true],
                    0x259a => [true, false, false, true],
                    0x259b => [true, true, true, false],
                    0x259c => [true, true, false, true],
                    0x259d => [false, true, false, false],
                    0x259e => [false, true, true, false],
                    _ => [false, true, true, true],
                };
                let places = [
                    (0..x(4), 0..y(4)),
                    (x(4)..w, 0..y(4)),
                    (0..x(4), y(4)..h),
                    (x(4)..w, y(4)..h),
                ];
                for ((xs, ys), filled) in places.into_iter().zip(quarters) {
                    if filled {
                        self.fill(xs, ys, 255);
                    }
                }
            }
        }
    }

    /// The Powerline arrows: a triangle from the whole of one side to a point in the
    /// middle of the other, filled or as two lines.
    fn powerline(&mut self, c: char) {
        let (w, h) = (self.w as f32, self.h as f32);
        let points_right = matches!(c, '\u{e0b0}' | '\u{e0b1}');
        let filled = matches!(c, '\u{e0b0}' | '\u{e0b2}');
        let (length, reach) = (w.hypot(h / 2.0), self.pen() / 2.0 + 0.5);
        self.shade(|px, py| {
            // How far the pixel is from the flat side, and from the nearer of the
            // top and the bottom: both slanted edges are then one.
            let x = if points_right { px } else { w - px };
            let y = py.min(h - py);
            let outside = (x * (h / 2.0) - y * w) / length;
            if filled {
                (0.5 - outside).clamp(0.0, 1.0)
            } else {
                (reach - outside.abs()).clamp(0.0, 1.0)
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(mask: &[u8], width: u32, x: u32, y: u32) -> u8 {
        mask[(y * width + x) as usize]
    }

    /// The character in a cell of 9 by 18 pixels with a stroke of 1.
    fn draw(c: char) -> Vec<u8> {
        sprite(c, 9, 18, 1).unwrap()
    }

    #[test]
    fn a_light_horizontal_line_is_one_row_at_mid_height() {
        let mask = draw('─');
        for y in 0..18 {
            for x in 0..9 {
                assert_eq!(at(&mask, 9, x, y), if y == 8 { 255 } else { 0 }, "{x},{y}");
            }
        }
    }

    #[test]
    fn a_light_vertical_line_is_one_column_in_the_middle() {
        let mask = draw('│');
        for y in 0..18 {
            for x in 0..9 {
                assert_eq!(at(&mask, 9, x, y), if x == 4 { 255 } else { 0 }, "{x},{y}");
            }
        }
    }

    #[test]
    fn heavy_lines_are_twice_as_thick() {
        let mask = draw('━');
        let rows: Vec<u32> = (0..18).filter(|&y| at(&mask, 9, 0, y) == 255).collect();
        assert_eq!(rows, [8, 9]);
        let mask = draw('┃');
        let columns: Vec<u32> = (0..9).filter(|&x| at(&mask, 9, x, 0) == 255).collect();
        assert_eq!(columns, [3, 4]);
    }

    #[test]
    fn corners_and_junctions_reach_exactly_the_edges_they_join() {
        // (character, touches top, right, bottom, left)
        let cases = [
            ('┌', false, true, true, false),
            ('┐', false, false, true, true),
            ('└', true, true, false, false),
            ('┘', true, false, false, true),
            ('├', true, true, true, false),
            ('┤', true, false, true, true),
            ('┬', false, true, true, true),
            ('┴', true, true, false, true),
            ('┼', true, true, true, true),
            ('╴', false, false, false, true),
            ('╵', true, false, false, false),
            ('╶', false, true, false, false),
            ('╷', false, false, true, false),
            ('╭', false, true, true, false),
            ('╮', false, false, true, true),
            ('╯', true, false, false, true),
            ('╰', true, true, false, false),
            ('╔', false, true, true, false),
            ('╬', true, true, true, true),
            ('┏', false, true, true, false),
            ('╋', true, true, true, true),
            ('╒', false, true, true, false),
            ('╜', true, false, false, true),
            ('╟', true, true, true, false),
            ('╤', false, true, true, true),
        ];
        for (c, top, right, bottom, left) in cases {
            let mask = draw(c);
            let any = |points: Vec<(u32, u32)>| points.iter().any(|&(x, y)| at(&mask, 9, x, y) > 0);
            assert_eq!(any((0..9).map(|x| (x, 0)).collect()), top, "{c} top");
            assert_eq!(any((0..18).map(|y| (8, y)).collect()), right, "{c} right");
            assert_eq!(any((0..9).map(|x| (x, 17)).collect()), bottom, "{c} bottom");
            assert_eq!(any((0..18).map(|y| (0, y)).collect()), left, "{c} left");
        }
    }

    #[test]
    fn lines_of_neighbouring_cells_meet() {
        // What leaves a cell on the right enters the next one on the left at the same rows.
        for (left, right) in [
            ('─', '┐'),
            ('┌', '─'),
            ('├', '┼'),
            ('━', '┓'),
            ('═', '╗'),
            ('╭', '─'),
            ('─', '╮'),
            ('╶', '╴'),
            ('╞', '═'),
            ('╟', '─'),
            ('─', '╌'),
            ('━', '┉'),
        ] {
            let (a, b) = (draw(left), draw(right));
            for y in 0..18 {
                assert_eq!(
                    at(&a, 9, 8, y) > 127,
                    at(&b, 9, 0, y) > 127,
                    "{left}{right} row {y}"
                );
            }
        }
        for (upper, lower) in [
            ('│', '┘'),
            ('┌', '│'),
            ('┬', '┼'),
            ('┃', '┛'),
            ('║', '╝'),
            ('╭', '│'),
            ('│', '╯'),
            ('╷', '╵'),
            ('╥', '║'),
            ('╤', '│'),
            ('│', '┊'),
            ('┃', '╏'),
        ] {
            let (a, b) = (draw(upper), draw(lower));
            for x in 0..9 {
                assert_eq!(
                    at(&a, 9, x, 17) > 127,
                    at(&b, 9, x, 0) > 127,
                    "{upper}/{lower} column {x}"
                );
            }
        }
    }

    #[test]
    fn a_double_line_is_two_lines_with_a_gap() {
        let mask = draw('═');
        let rows: Vec<u32> = (0..18).filter(|&y| at(&mask, 9, 4, y) == 255).collect();
        assert_eq!(rows, [7, 9]);
        let mask = draw('║');
        let columns: Vec<u32> = (0..9).filter(|&x| at(&mask, 9, x, 4) == 255).collect();
        assert_eq!(columns, [3, 5]);
    }

    /// The pixels that are set, as rows of `#` and `.`.
    fn picture(c: char, width: u32, height: u32) -> Vec<String> {
        let mask = sprite(c, width, height, 1).unwrap();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| {
                        if at(&mask, width, x, y) == 255 {
                            '#'
                        } else {
                            '.'
                        }
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn double_lines_turn_corners_without_crossing() {
        assert_eq!(
            picture('╔', 7, 7),
            [
                ".......", ".......", "..#####", "..#....", "..#.###", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╝', 7, 7),
            [
                "..#.#..", "..#.#..", "###.#..", "....#..", "#####..", ".......", "......."
            ]
        );
        assert_eq!(
            picture('╬', 7, 7),
            [
                "..#.#..", "..#.#..", "###.###", ".......", "###.###", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╠', 7, 7),
            [
                "..#.#..", "..#.#..", "..#.###", "..#....", "..#.###", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╦', 7, 7),
            [
                ".......", ".......", "#######", ".......", "###.###", "..#.#..", "..#.#.."
            ]
        );
    }

    #[test]
    fn single_and_double_lines_join_as_they_do_in_print() {
        // A single line ends at the double line it meets, and crosses one it runs through.
        assert_eq!(
            picture('╟', 7, 7),
            [
                "..#.#..", "..#.#..", "..#.#..", "..#.###", "..#.#..", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╢', 7, 7),
            [
                "..#.#..", "..#.#..", "..#.#..", "###.#..", "..#.#..", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╧', 7, 7),
            [
                "...#...", "...#...", "#######", ".......", "#######", ".......", "......."
            ]
        );
        assert_eq!(
            picture('╫', 7, 7),
            [
                "..#.#..", "..#.#..", "..#.#..", "#######", "..#.#..", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╤', 7, 7),
            [
                ".......", ".......", "#######", ".......", "#######", "...#...", "...#..."
            ]
        );
        assert_eq!(
            picture('╒', 7, 7),
            [
                ".......", ".......", "...####", "...#...", "...####", "...#...", "...#..."
            ]
        );
        assert_eq!(
            picture('╓', 7, 7),
            [
                ".......", ".......", ".......", "..#####", "..#.#..", "..#.#..", "..#.#.."
            ]
        );
        assert_eq!(
            picture('╪', 7, 7),
            [
                "...#...", "...#...", "#######", "...#...", "#######", "...#...", "...#..."
            ]
        );
    }

    #[test]
    fn light_and_heavy_lines_join_in_the_middle() {
        assert_eq!(
            picture('┍', 6, 6),
            ["......", "......", "..####", "..####", "..#...", "..#..."]
        );
        assert_eq!(
            picture('╼', 6, 6),
            ["......", "......", "######", "..####", "......", "......"]
        );
        assert_eq!(
            picture('┎', 6, 6),
            ["......", "......", "..####", "..##..", "..##..", "..##.."]
        );
        assert_eq!(
            picture('╿', 6, 6),
            ["..##..", "..##..", "..##..", "..#...", "..#...", "..#..."]
        );
        assert_eq!(
            picture('┼', 5, 5),
            ["..#..", "..#..", "#####", "..#..", "..#.."]
        );
    }

    #[test]
    fn a_rounded_corner_is_smooth_and_leaves_its_outer_corner_empty() {
        let mask = draw('╭');
        assert_eq!(at(&mask, 9, 0, 0), 0);
        assert_eq!(at(&mask, 9, 4, 8), 0, "the square corner point is cut off");
        assert!(mask.iter().any(|&v| v > 0 && v < 255), "anti-aliased");
        // The other three are the same shape turned over.
        let flipped = |c: char, across: bool, down: bool| -> Vec<u8> {
            let other = draw(c);
            (0..18u32)
                .flat_map(|y| (0..9u32).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let x = if across { 8 - x } else { x };
                    let y = if down { 17 - y } else { y };
                    at(&other, 9, x, y)
                })
                .collect()
        };
        assert_eq!(flipped('╮', true, false), mask);
        // An 18-pixel cell has its line one row above the middle, so turned upside down
        // the shape sits one row lower: compare the rows that both have.
        let upside_down = flipped('╰', false, true);
        for y in 0..17u32 {
            for x in 0..9u32 {
                assert_eq!(
                    at(&upside_down, 9, x, y + 1),
                    at(&mask, 9, x, y),
                    "╰ at {x},{y}"
                );
            }
        }
    }

    #[test]
    fn dashed_lines_have_gaps_and_tile_evenly() {
        for (c, dashes) in [('╌', 2), ('┄', 3), ('┈', 4), ('╍', 2), ('┅', 3), ('┉', 4)]
        {
            let mask = draw(c);
            let row: Vec<bool> = (0..9).map(|x| at(&mask, 9, x, 8) == 255).collect();
            let starts = (0..9)
                .filter(|&x| row[x] && (x == 0 || !row[x - 1]))
                .count();
            assert_eq!(starts, dashes, "{c}");
            assert!(
                row[0] && !row[8],
                "{c} starts with a dash and ends with a gap"
            );
        }
        for (c, dashes) in [('╎', 2), ('┆', 3), ('┊', 4), ('╏', 2), ('┇', 3), ('┋', 4)]
        {
            let mask = draw(c);
            let column: Vec<bool> = (0..18).map(|y| at(&mask, 9, 4, y) == 255).collect();
            let starts = (0..18)
                .filter(|&y| column[y] && (y == 0 || !column[y - 1]))
                .count();
            assert_eq!(starts, dashes, "{c}");
            assert!(
                column[0] && !column[17],
                "{c} starts with a dash and ends with a gap"
            );
        }
    }

    #[test]
    fn diagonals_run_from_corner_to_corner() {
        let rising = draw('╱');
        assert!(at(&rising, 9, 8, 0) > 0 && at(&rising, 9, 0, 17) > 0);
        assert_eq!((at(&rising, 9, 0, 0), at(&rising, 9, 8, 17)), (0, 0));
        let falling = draw('╲');
        assert!(at(&falling, 9, 0, 0) > 0 && at(&falling, 9, 8, 17) > 0);
        assert_eq!((at(&falling, 9, 8, 0), at(&falling, 9, 0, 17)), (0, 0));
        let cross = draw('╳');
        for i in 0..9 * 18 {
            assert_eq!(cross[i], rising[i].max(falling[i]));
        }
    }

    #[test]
    fn halves_and_quadrants_are_cut_at_the_same_place() {
        let (upper, lower, left, right, full) =
            (draw('▀'), draw('▄'), draw('▌'), draw('▐'), draw('█'));
        assert!(full.iter().all(|&v| v == 255));
        for i in 0..9 * 18 {
            assert_eq!(upper[i] as u32 + lower[i] as u32, 255);
            assert_eq!(left[i] as u32 + right[i] as u32, 255);
        }
        assert_eq!((0..18).filter(|&y| at(&upper, 9, 0, y) == 255).count(), 9);
        assert_eq!((0..9).filter(|&x| at(&left, 9, x, 0) == 255).count(), 5);
        let (three, one) = (draw('▛'), draw('▗'));
        for i in 0..9 * 18 {
            assert_eq!(three[i] as u32 + one[i] as u32, 255);
        }
    }

    #[test]
    fn each_quadrant_character_fills_its_quarters() {
        // (character, upper left, upper right, lower left, lower right)
        let cases = [
            ('▖', false, false, true, false),
            ('▗', false, false, false, true),
            ('▘', true, false, false, false),
            ('▙', true, false, true, true),
            ('▚', true, false, false, true),
            ('▛', true, true, true, false),
            ('▜', true, true, false, true),
            ('▝', false, true, false, false),
            ('▞', false, true, true, false),
            ('▟', false, true, true, true),
        ];
        for (c, upper_left, upper_right, lower_left, lower_right) in cases {
            let mask = draw(c);
            let filled = |x: u32, y: u32| at(&mask, 9, x, y) == 255;
            assert_eq!(
                (filled(0, 0), filled(8, 0), filled(0, 17), filled(8, 17)),
                (upper_left, upper_right, lower_left, lower_right),
                "{c}"
            );
            assert!(mask.iter().all(|&v| v == 0 || v == 255), "{c}");
        }
    }

    #[test]
    fn eighths_grow_from_the_bottom_and_from_the_left() {
        let heights: Vec<usize> = "▁▂▃▄▅▆▇█"
            .chars()
            .map(|c| {
                let mask = draw(c);
                (0..18).filter(|&y| at(&mask, 9, 0, y) == 255).count()
            })
            .collect();
        assert_eq!(heights, [2, 4, 7, 9, 11, 13, 16, 18]);
        let mask = draw('▁');
        assert_eq!(
            (
                at(&mask, 9, 0, 15),
                at(&mask, 9, 0, 16),
                at(&mask, 9, 0, 17)
            ),
            (0, 255, 255)
        );
        let widths: Vec<usize> = "▏▎▍▌▋▊▉█"
            .chars()
            .map(|c| {
                let mask = draw(c);
                (0..9).filter(|&x| at(&mask, 9, x, 0) == 255).count()
            })
            .collect();
        assert_eq!(widths, [1, 2, 3, 5, 6, 7, 8, 9]);
        let mask = draw('▏');
        assert_eq!((at(&mask, 9, 0, 9), at(&mask, 9, 1, 9)), (255, 0));
        // The two eighths at the far sides.
        let top = draw('▔');
        assert_eq!(
            (0..18)
                .filter(|&y| at(&top, 9, 4, y) == 255)
                .collect::<Vec<u32>>(),
            [0, 1]
        );
        let side = draw('▕');
        assert_eq!(
            (0..9)
                .filter(|&x| at(&side, 9, x, 4) == 255)
                .collect::<Vec<u32>>(),
            [8]
        );
    }

    #[test]
    fn shades_are_flat() {
        for (c, value) in [('░', 64), ('▒', 128), ('▓', 191)] {
            assert!(draw(c).iter().all(|&v| v == value), "{c}");
        }
    }

    #[test]
    fn powerline_arrows_fill_from_the_flat_side_to_a_point() {
        let mask = draw('\u{e0b0}');
        assert!((0..18).all(|y| at(&mask, 9, 0, y) > 0));
        assert_eq!((at(&mask, 9, 8, 0), at(&mask, 9, 8, 17)), (0, 0));
        assert!(at(&mask, 9, 7, 8) > 0 || at(&mask, 9, 7, 9) > 0);
        assert_eq!(at(&mask, 9, 0, 8), 255, "solid at the flat side");
        let mirrored = draw('\u{e0b2}');
        for y in 0..18 {
            for x in 0..9 {
                assert_eq!(at(&mask, 9, x, y), at(&mirrored, 9, 8 - x, y));
            }
        }
        for y in 0..9 {
            for x in 0..9 {
                assert_eq!(at(&mask, 9, x, y), at(&mask, 9, x, 17 - y));
            }
        }
        let filled: u32 = mask.iter().map(|&v| v as u32).sum();
        let outline = draw('\u{e0b1}');
        let drawn: u32 = outline.iter().map(|&v| v as u32).sum();
        assert!(drawn > 0 && drawn < filled / 2);
        assert!(at(&outline, 9, 0, 0) > 0 && at(&outline, 9, 0, 17) > 0);
        assert_eq!(at(&outline, 9, 0, 8), 0, "an outline is open in the middle");
        let other = draw('\u{e0b3}');
        for y in 0..18 {
            for x in 0..9 {
                assert_eq!(at(&outline, 9, x, y), at(&other, 9, 8 - x, y));
            }
        }
    }

    #[test]
    fn a_thicker_stroke_makes_thicker_lines() {
        let mask = sprite('┼', 18, 36, 2).unwrap();
        let rows: Vec<u32> = (0..36).filter(|&y| at(&mask, 18, 0, y) == 255).collect();
        assert_eq!(rows, [17, 18]);
        let columns: Vec<u32> = (0..18).filter(|&x| at(&mask, 18, x, 0) == 255).collect();
        assert_eq!(columns, [8, 9]);
        let mask = sprite('═', 18, 36, 2).unwrap();
        let rows: Vec<u32> = (0..36).filter(|&y| at(&mask, 18, 0, y) == 255).collect();
        assert_eq!(rows, [15, 16, 19, 20]);
        // No stroke at all is taken for the thinnest one.
        assert_eq!(sprite('─', 9, 18, 0), sprite('─', 9, 18, 1));
    }

    #[test]
    fn every_shape_can_be_drawn_at_any_size() {
        let all = ('\u{2500}'..='\u{259f}').chain('\u{e0b0}'..='\u{e0b3}');
        for c in all {
            assert!(draws(c), "{c:?}");
            for (w, h, stroke) in [
                (0, 0, 1),
                (0, 5, 1),
                (5, 0, 1),
                (1, 1, 1),
                (1, 1, 5),
                (2, 3, 1),
                (7, 15, 1),
                (9, 18, 1),
                (10, 20, 2),
                (18, 36, 2),
                (30, 61, 4),
                (3, 200, 90),
                (200, 3, u32::MAX),
            ] {
                assert_eq!(
                    sprite(c, w, h, stroke).map(|mask| mask.len()),
                    Some((w * h) as usize),
                    "{c:?} at {w}x{h}"
                );
            }
        }
        for c in ['a', ' ', '\u{24ff}', '\u{25a0}', '\u{e0b4}', '\u{e0af}'] {
            assert!(!draws(c));
            assert_eq!(sprite(c, 9, 18, 1), None);
        }
    }

    #[test]
    fn no_shape_is_empty() {
        // Every character in the ranges draws something at a normal size.
        for c in ('\u{2500}'..='\u{259f}').chain('\u{e0b0}'..='\u{e0b3}') {
            assert!(
                sprite(c, 9, 18, 1).unwrap().iter().any(|&v| v > 0),
                "{c:?} is empty"
            );
        }
    }

    /// The arms a box drawing character has by its Unicode name: up, right, down and
    /// left, each 0 for none, 1 light, 2 heavy, 3 double. `None` for the characters that
    /// are not made of arms.
    fn arms_by_name(name: &str) -> Option<[u8; 4]> {
        let name = name.strip_prefix("BOX DRAWINGS ").expect(name);
        if ["DASH", "ARC", "DIAGONAL"]
            .iter()
            .any(|word| name.contains(word))
        {
            return None;
        }
        let (mut arms, mut weight) = ([0; 4], 0);
        // "DOWN LIGHT AND RIGHT UP HEAVY": a weight is for the directions named with
        // it, and "LIGHT DOWN AND RIGHT": for the ones after it that have none.
        for part in name.split(" AND ") {
            for word in part.split(' ') {
                weight = match word {
                    "LIGHT" | "SINGLE" => 1,
                    "HEAVY" => 2,
                    "DOUBLE" => 3,
                    _ => weight,
                };
            }
            assert_ne!(weight, 0, "{name}");
            for word in part.split(' ') {
                let which: &[usize] = match word {
                    "UP" => &[0],
                    "RIGHT" => &[1],
                    "DOWN" => &[2],
                    "LEFT" => &[3],
                    "VERTICAL" => &[0, 2],
                    "HORIZONTAL" => &[1, 3],
                    _ => &[],
                };
                for &arm in which {
                    arms[arm] = weight;
                }
            }
        }
        Some(arms)
    }

    #[test]
    fn every_box_character_has_the_lines_its_name_says() {
        let names = include_str!("../../tests/fixtures/box-drawing-names.txt");
        assert_eq!(names.lines().count(), 128);
        let mut checked = 0;
        for (c, name) in ('\u{2500}'..='\u{257f}').zip(names.lines()) {
            let Some(arms) = arms_by_name(name) else {
                continue;
            };
            checked += 1;
            // In a cell of 11 by 11 a light line is pixel 5, a heavy one 4 and 5, a
            // double one 4 and 6: at each edge exactly those, or nothing.
            let mask = sprite(c, 11, 11, 1).unwrap();
            let set = |points: Vec<(u32, u32)>| -> Vec<usize> {
                let on = |&(x, y): &(u32, u32)| at(&mask, 11, x, y) == 255;
                (0..11).filter(|&index| on(&points[index])).collect()
            };
            let expected =
                |arm: u8| -> &[usize] { [&[][..], &[5], &[4, 5], &[4, 6]][arm as usize] };
            let edges = [
                ("top", set((0..11).map(|x| (x, 0)).collect())),
                ("right", set((0..11).map(|y| (10, y)).collect())),
                ("bottom", set((0..11).map(|x| (x, 10)).collect())),
                ("left", set((0..11).map(|y| (0, y)).collect())),
            ];
            for ((edge, found), arm) in edges.iter().zip(arms) {
                assert_eq!(found, expected(arm), "{c} {name}: {edge}");
            }
            assert!(
                mask.iter().all(|&v| v == 0 || v == 255),
                "{c} is not smooth"
            );
        }
        assert_eq!(checked, 128 - 12 - 4 - 3);
    }

    #[test]
    fn blocks_fit_together_in_a_cell_of_any_size() {
        // Menlo's cell is 17 pixels high: the upper and the lower half still share
        // one cut, and so does everything else that belongs together.
        for (w, h) in [(9, 17), (7, 15), (10, 21), (5, 11), (9, 18), (3, 3), (1, 1)] {
            let draw = |c: char| sprite(c, w, h, 1).unwrap();
            for (a, b) in [
                ('▀', '▄'),
                ('▌', '▐'),
                ('▔', '▇'),
                ('▉', '▕'),
                ('▛', '▗'),
                ('▙', '▝'),
                ('▚', '▞'),
                ('▜', '▖'),
                ('▟', '▘'),
            ] {
                let (a_mask, b_mask) = (draw(a), draw(b));
                let whole = (0..a_mask.len()).all(|i| a_mask[i] as u32 + b_mask[i] as u32 == 255);
                assert!(whole, "{a} and {b} at {w}x{h}");
            }
            // A half is its two quarters.
            for (half, one, other) in [
                ('▄', '▖', '▗'),
                ('▀', '▘', '▝'),
                ('▌', '▘', '▖'),
                ('▐', '▝', '▗'),
            ] {
                let (half_mask, one_mask, other_mask) = (draw(half), draw(one), draw(other));
                let same =
                    (0..half_mask.len()).all(|i| half_mask[i] == one_mask[i].max(other_mask[i]));
                assert!(same, "{half} is {one} and {other} at {w}x{h}");
            }
        }
    }
}

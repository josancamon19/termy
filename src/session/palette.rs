//! The colors a session draws with and reports to programs that ask.
//!
//! Indices follow the terminal engine: 0–15 the named colors, 16–231 the color cube,
//! 232–255 the gray ramp, then the special ones below.

use crate::config::{Colors, Rgb};

pub const FOREGROUND: usize = 256;
pub const BACKGROUND: usize = 257;
pub const CURSOR: usize = 258;
/// The first of eight dimmed versions of colors 0–7.
pub const DIM_BLACK: usize = 259;
pub const BRIGHT_FOREGROUND: usize = 267;
pub const DIM_FOREGROUND: usize = 268;
/// How many colors there are.
pub const COUNT: usize = 269;

/// Every color a program can refer to by number or by name, as the config file gives
/// them. A program may replace entries for itself; those live in the engine.
#[derive(Clone, PartialEq, Debug)]
pub struct Palette {
    colors: [Rgb; COUNT],
}

impl Palette {
    pub fn from_config(colors: &Colors) -> Palette {
        let mut palette = [colors.foreground; COUNT];

        let named = [
            colors.black,
            colors.red,
            colors.green,
            colors.yellow,
            colors.blue,
            colors.magenta,
            colors.cyan,
            colors.white,
            colors.bright_black,
            colors.bright_red,
            colors.bright_green,
            colors.bright_yellow,
            colors.bright_blue,
            colors.bright_magenta,
            colors.bright_cyan,
            colors.bright_white,
        ];
        palette[..16].copy_from_slice(&named);

        // The xterm cube: six levels per channel.
        const LEVELS: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
        for (index, color) in palette[16..232].iter_mut().enumerate() {
            *color = Rgb::new(LEVELS[index / 36], LEVELS[index / 6 % 6], LEVELS[index % 6]);
        }
        for (step, color) in palette[232..256].iter_mut().enumerate() {
            let gray = 8 + 10 * step as u8;
            *color = Rgb::new(gray, gray, gray);
        }

        palette[FOREGROUND] = colors.foreground;
        palette[BACKGROUND] = colors.background;
        palette[CURSOR] = colors.cursor;
        for index in 0..8 {
            palette[DIM_BLACK + index] = dimmed(named[index], colors.background);
        }
        palette[BRIGHT_FOREGROUND] = colors.bright_white;
        palette[DIM_FOREGROUND] = dimmed(colors.foreground, colors.background);

        Palette { colors: palette }
    }

    /// The color at `index`; the foreground for an index that does not exist.
    pub fn get(&self, index: usize) -> Rgb {
        self.colors
            .get(index)
            .copied()
            .unwrap_or(self.colors[FOREGROUND])
    }
}

/// `color` as faint text shows it: three quarters of the way from the background.
pub(crate) fn dimmed(color: Rgb, background: Rgb) -> Rgb {
    let mix =
        |color: u8, background: u8| ((3 * u16::from(color) + u16::from(background) + 2) / 4) as u8;
    Rgb::new(
        mix(color.r, background.r),
        mix(color.g, background.g),
        mix(color.b, background.b),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_layout() {
        let c = crate::config::Config::default().colors;
        let p = Palette::from_config(&c);
        assert_eq!(
            (p.get(0), p.get(1), p.get(15)),
            (c.black, c.red, c.bright_white)
        );
        assert_eq!(p.get(16), Rgb::new(0, 0, 0));
        assert_eq!(p.get(21), Rgb::new(0, 0, 0xff));
        assert_eq!(p.get(196), Rgb::new(0xff, 0, 0));
        assert_eq!(p.get(231), Rgb::new(0xff, 0xff, 0xff));
        assert_eq!(p.get(67), Rgb::new(0x5f, 0x87, 0xaf));
        assert_eq!(
            (p.get(232), p.get(255)),
            (Rgb::new(8, 8, 8), Rgb::new(0xee, 0xee, 0xee))
        );
        assert_eq!(
            (p.get(FOREGROUND), p.get(BACKGROUND), p.get(CURSOR)),
            (c.foreground, c.background, c.cursor)
        );
        assert_eq!(p.get(BRIGHT_FOREGROUND), c.bright_white);
        assert_eq!(p.get(9999), c.foreground);
    }

    #[test]
    fn dim_colors_blend_three_quarters_toward_the_color() {
        let c = crate::config::Config::default().colors;
        let p = Palette::from_config(&c);
        let mix = |a: u8, b: u8| ((a as f32) * 0.75 + (b as f32) * 0.25).round() as u8;
        assert_eq!(
            p.get(DIM_BLACK + 1),
            Rgb::new(
                mix(c.red.r, c.background.r),
                mix(c.red.g, c.background.g),
                mix(c.red.b, c.background.b)
            )
        );
        assert_eq!(p.get(DIM_FOREGROUND).r, mix(c.foreground.r, c.background.r));
    }

    #[test]
    fn the_sixteen_named_colors_are_in_ansi_order() {
        let c = crate::config::Config::default().colors;
        let p = Palette::from_config(&c);
        let named = [
            c.black,
            c.red,
            c.green,
            c.yellow,
            c.blue,
            c.magenta,
            c.cyan,
            c.white,
            c.bright_black,
            c.bright_red,
            c.bright_green,
            c.bright_yellow,
            c.bright_blue,
            c.bright_magenta,
            c.bright_cyan,
            c.bright_white,
        ];
        for (index, color) in named.into_iter().enumerate() {
            assert_eq!(p.get(index), color, "color {index}");
        }
    }

    #[test]
    fn every_dim_color_is_its_normal_color_dimmed() {
        let c = crate::config::Config::default().colors;
        let p = Palette::from_config(&c);
        let mix = |a: u8, b: u8| ((a as f32) * 0.75 + (b as f32) * 0.25).round() as u8;
        for index in 0..8 {
            let normal = p.get(index);
            assert_eq!(
                p.get(DIM_BLACK + index).g,
                mix(normal.g, c.background.g),
                "dim {index}"
            );
        }
        assert_eq!(DIM_BLACK + 8, BRIGHT_FOREGROUND);
        assert_eq!(DIM_FOREGROUND + 1, COUNT);
    }

    #[test]
    fn the_layout_is_the_engines() {
        use alacritty_terminal::vte::ansi::NamedColor;
        assert_eq!(COUNT, alacritty_terminal::term::color::COUNT);
        assert_eq!(FOREGROUND, NamedColor::Foreground as usize);
        assert_eq!(BACKGROUND, NamedColor::Background as usize);
        assert_eq!(CURSOR, NamedColor::Cursor as usize);
        assert_eq!(DIM_BLACK, NamedColor::DimBlack as usize);
        assert_eq!(BRIGHT_FOREGROUND, NamedColor::BrightForeground as usize);
        assert_eq!(DIM_FOREGROUND, NamedColor::DimForeground as usize);
    }
}

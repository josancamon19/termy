//! Fonts through CoreText: the cell's measures, and characters as pixels.

use std::collections::HashMap;

use core_foundation::attributed_string::CFMutableAttributedString;
use core_foundation::base::{CFRange, CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::base::{kCGBitmapByteOrder32Little, kCGImageAlphaPremultipliedFirst};
use core_graphics::color_space::{CGColorSpace, kCGColorSpaceSRGB};
use core_graphics::context::CGContext;
use core_graphics::font::CGGlyph;
use core_graphics::geometry::{CGAffineTransform, CGPoint, CGRect, CGSize};
use core_text::font::{self as ct_font, CTFont, CTFontRef};
use core_text::font_descriptor::{
    self, CTFontSymbolicTraits, kCTFontBoldTrait, kCTFontColorGlyphsTrait,
    kCTFontFamilyNameAttribute, kCTFontItalicTrait, kCTFontOrientationDefault,
    kCTFontStyleNameAttribute,
};
use core_text::line::CTLine;
use core_text::string_attributes::kCTFontAttributeName;

use crate::config::FontConfig;

/// The measures of a cell, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metrics {
    pub cell_width: u32,
    pub cell_height: u32,
    /// From the bottom of the cell up to the line the letters stand on.
    pub baseline: u32,
    /// From the top of the cell down to the top of an underline.
    pub underline_position: u32,
    pub underline_thickness: u32,
    /// From the top of the cell down to the top of a line through the text.
    pub strikeout_position: u32,
    /// The thickness of a light line in the shapes Termy draws itself.
    pub stroke: u32,
}

/// A character as pixels: only the rows and columns that have ink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Where its top left corner is, from the top left corner of the character's first
    /// cell.
    pub left: i32,
    pub top: i32,
    /// Four bytes a pixel, blue, green, red and alpha with the colors multiplied by
    /// alpha, where a mask has one byte of coverage.
    pub color: bool,
    /// Row after row from the top.
    pub data: Vec<u8>,
}

/// How many characters have the font that draws them remembered, at most. A program
/// can print every character there is.
pub const MAX_REMEMBERED: usize = 4096;

/// The font used when the configured one is not installed: every Mac has it.
const STAND_IN: &str = "Menlo";
/// What CoreText answers with when no font has a character.
const LAST_RESORT: &str = "LastResort";
/// How far a font without an italic face leans: the tangent of 12 degrees.
const SLANT: f64 = 0.2126;
/// The longest text laid out as one: a character and what combines with it.
const MAX_TEXT: usize = 128;
/// How many pixels around the box CoreText gives for a glyph are looked at for ink: the
/// edges of what is drawn are soft, and reach a little past it.
const MARGIN: f64 = 1.0;

#[allow(non_upper_case_globals)]
const kCGImageAlphaOnly: u32 = 7;

// The `core-text` crate leaves this function out.
unsafe extern "C" {
    fn CTFontCreateForString(current: CTFontRef, string: CFStringRef, range: CFRange) -> CTFontRef;
}

/// The configured font in its four styles, and the fonts that stand in for it.
pub struct Fonts {
    /// Regular, bold, italic, bold italic.
    faces: [Face; 4],
    fallbacks: Vec<CTFont>,
    metrics: Metrics,
    thicken: bool,
    /// For characters the configured font lacks: the font that has them, `None` when
    /// no font has.
    remembered: HashMap<char, Option<CTFont>>,
}

struct Face {
    font: CTFont,
    /// The family has no such face: this is the upright one, to be drawn leaning.
    slanted: bool,
}

/// Glyphs of one font, placed along a line.
struct Run {
    font: CTFont,
    glyphs: Vec<CGGlyph>,
    positions: Vec<CGPoint>,
}

/// What is to be drawn for a character.
struct Picture {
    runs: Vec<Run>,
    /// How far the pen moves.
    advance: f64,
    /// All of it comes from the configured font.
    own: bool,
    slanted: bool,
    color: bool,
}

/// A rectangle with its `y` counted upwards.
#[derive(Debug, Clone, Copy)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Fonts {
    /// Loads the configured font at `scale` pixels a point. The second value is a
    /// sentence for the user when the font is not what they asked for.
    pub fn load(config: &FontConfig, scale: f32) -> (Fonts, Option<String>) {
        Self::load_with_metrics(config, scale, |_| {})
    }

    /// Report the cell metrics as soon as the regular face is ready. The shell
    /// can initialize while CoreText loads other styles and fallback families.
    pub fn load_with_metrics(
        config: &FontConfig,
        scale: f32,
        ready: impl FnOnce(Metrics),
    ) -> (Fonts, Option<String>) {
        let size = f64::from(config.size) * f64::from(scale);
        let size = if size.is_finite() {
            size.max(1.0)
        } else {
            14.0
        };
        let (regular, warning) = match face(&config.family, &config.style, size) {
            Some((font, true)) => (font, None),
            Some((font, false)) => {
                let warning = format!(
                    "the font \"{}\" has no style \"{}\": using {}",
                    config.family,
                    config.style,
                    font.style_name()
                );
                (font, Some(warning))
            }
            None => {
                let warning = format!(
                    "the font \"{}\" is not installed: using {STAND_IN}",
                    config.family
                );
                (described(STAND_IN, "Regular", size), Some(warning))
            }
        };

        let metrics = measure(&regular, size, config.line_height);
        ready(metrics);
        let or_slanted = |found: Option<CTFont>, upright: &CTFont| match found {
            Some(font) => Face {
                font,
                slanted: false,
            },
            None => Face {
                font: upright.clone(),
                slanted: true,
            },
        };
        let bold = with_trait(&regular, kCTFontBoldTrait).unwrap_or_else(|| regular.clone());
        let italic = or_slanted(with_trait(&regular, kCTFontItalicTrait), &regular);
        let bold_italic = or_slanted(with_trait(&bold, kCTFontItalicTrait), &bold);
        let upright = |font: CTFont| Face {
            font,
            slanted: false,
        };

        let fallbacks = config.fallback.iter();
        let fallbacks = fallbacks.filter_map(|family| face(family, &config.style, size));
        let fonts = Fonts {
            metrics,
            faces: [upright(regular), upright(bold), italic, bold_italic],
            fallbacks: fallbacks.map(|(font, _)| font).collect(),
            thicken: config
                .thicken
                .unwrap_or_else(|| scale == 1.0 && config.style.eq_ignore_ascii_case("Light")),
            remembered: HashMap::new(),
        };
        (fonts, warning)
    }

    pub fn metrics(&self) -> Metrics {
        self.metrics
    }

    /// Whether the configured font itself has the character.
    pub fn has(&self, c: char) -> bool {
        glyph(&self.faces[0].font, c).is_some()
    }

    /// The picture of `text`: one character, which may be followed by characters that
    /// combine with it. The character takes `cells` cells, one or two, and its picture
    /// may cover `room` cells: one more when the cell after it is free. `None` when
    /// there is nothing to draw.
    pub fn rasterize(
        &mut self,
        text: &str,
        bold: bool,
        italic: bool,
        cells: u32,
        room: u32,
    ) -> Option<Bitmap> {
        let mut chars = text.chars();
        let first = chars.next()?;
        let alone = chars.next().is_none() || text.len() > MAX_TEXT;
        let together = if alone {
            None
        } else {
            self.laid_out(text, bold, italic)
        };
        let picture = match together {
            Some(picture) => picture,
            // Alone, or with something only the font of last resort has: the first
            // character stands for all of it.
            None => self.single(first, bold, italic)?,
        };
        let cells = cells.clamp(1, 2);
        self.draw(&picture, cells, room.clamp(cells, cells + 1))
    }

    /// How many characters have their font remembered.
    #[cfg(test)]
    fn remembered(&self) -> usize {
        self.remembered.len()
    }

    fn face(&self, bold: bool, italic: bool) -> &Face {
        &self.faces[usize::from(bold) | usize::from(italic) << 1]
    }

    /// One character: from the configured font, else from the first other font that
    /// has it.
    fn single(&mut self, c: char, bold: bool, italic: bool) -> Option<Picture> {
        // The faces of a family do not all have the same characters.
        let styled = self.face(bold, italic);
        let faces = [(styled, styled.slanted), (&self.faces[0], italic)];
        for (face, slanted) in faces {
            if let Some(glyph) = glyph(&face.font, c) {
                return Some(Picture::of(face.font.clone(), glyph, true, slanted));
            }
        }
        let font = self.other(c)?;
        // Its bold face, when it has one with this character. It is left upright.
        let heavier = bold.then(|| with_trait(&font, kCTFontBoldTrait)).flatten();
        let heavier = heavier.filter(|bold| glyph(bold, c).is_some());
        let font = heavier.unwrap_or(font);
        let glyph = glyph(&font, c)?;
        Some(Picture::of(font, glyph, false, false))
    }

    /// The font for a character the configured font lacks: the configured fallbacks in
    /// their order, then the one CoreText suggests.
    fn other(&mut self, c: char) -> Option<CTFont> {
        if let Some(answer) = self.remembered.get(&c) {
            return answer.clone();
        }
        let has = |font: &CTFont| glyph(font, c).is_some();
        let configured = self.fallbacks.iter().find(|font| has(font)).cloned();
        let found = configured.or_else(|| suggested(&self.faces[0].font, c).filter(has));
        if self.remembered.len() >= MAX_REMEMBERED {
            self.remembered.clear();
        }
        self.remembered.insert(c, found.clone());
        found
    }

    /// Several characters as CoreText lays them out in a line, with the fonts it
    /// picks. `None` when it finds no font for some of it.
    fn laid_out(&self, text: &str, bold: bool, italic: bool) -> Option<Picture> {
        let face = self.face(bold, italic);
        let mut string = CFMutableAttributedString::new();
        string.replace_str(&CFString::new(text), CFRange::init(0, 0));
        let whole = CFRange::init(0, string.char_len());
        // SAFETY: the attribute's name is a constant of CoreText that lives as long as
        // the process.
        let name = unsafe { kCTFontAttributeName };
        string.set_attribute(whole, name, &face.font);
        let line = CTLine::new_with_attributed_string(string.as_concrete_TypeRef());

        let own_name = face.font.postscript_name();
        let mut picture = Picture {
            runs: Vec::new(),
            advance: line.get_typographic_bounds().width,
            own: true,
            slanted: false,
            color: false,
        };
        for run in line.glyph_runs().iter() {
            // SAFETY: as above; the string is not ours to release, which the get rule
            // says.
            let key = unsafe { CFString::wrap_under_get_rule(name) };
            let font = run.attributes()?.find(key)?.downcast::<CTFont>()?;
            let font_name = font.postscript_name();
            if font_name == LAST_RESORT {
                return None;
            }
            picture.own &= font_name == own_name;
            picture.color |= colored(&font);
            picture.runs.push(Run {
                font,
                glyphs: run.glyphs().into_owned(),
                positions: run.positions().into_owned(),
            });
        }
        picture.slanted = picture.own && face.slanted;
        Some(picture)
    }

    fn draw(&self, picture: &Picture, cells: u32, room: u32) -> Option<Bitmap> {
        let ink = picture.ink()?;
        let (cell_width, cell_height) = (
            f64::from(self.metrics.cell_width),
            f64::from(self.metrics.cell_height),
        );
        let room_width = f64::from(room) * cell_width;
        // Where the pen is put, from the lower left corner of the first cell, and how
        // much smaller than its own size the picture is drawn.
        let (mut x, mut y, mut scale) = (0.0, f64::from(self.metrics.baseline), 1.0);
        // The part of the cells the picture is drawn into: left, bottom, right, top.
        let area: Rect;
        if picture.own {
            // At the cell's left edge on the baseline, at its own size, wherever the
            // ink falls: up to a cell away on every side.
            let lean = if picture.slanted { SLANT } else { 0.0 };
            area = Rect {
                x0: ((ink.x0 + lean * ink.y0).floor() - MARGIN).max(-cell_width),
                y0: ((y + ink.y0).floor() - MARGIN).max(-cell_height),
                x1: ((ink.x1 + lean * ink.y1).ceil() + MARGIN).min(room_width + cell_width),
                y1: ((y + ink.y1).ceil() + MARGIN).min(2.0 * cell_height),
            };
        } else {
            // A picture from another font is made to fit: smaller until its ink is
            // no wider than its room and no taller than the cell.
            let (ink_width, ink_height) = (ink.x1 - ink.x0, ink.y1 - ink.y0);
            for (size, limit) in [(ink_width, room_width), (ink_height, cell_height)] {
                if size > limit {
                    scale = f64::min(scale, limit / size);
                }
            }
            // Where its font would put it, in the middle of its own cells, when it is
            // made for cells this wide. A font made for wider ones may put the ink
            // anywhere in them: then the ink goes in the middle of the own cells
            // when it fits them, and else starts at their left edge and goes on into
            // the free cell.
            let (advance, ink_width) = (picture.advance * scale, ink_width * scale);
            let own_width = f64::from(cells) * cell_width;
            if advance <= own_width {
                x = (own_width - advance) / 2.0;
            } else if ink_width <= own_width {
                x = (own_width - ink_width) / 2.0 - ink.x0 * scale;
            }
            // At its own size it starts on a whole pixel, as the glyphs of the
            // configured font do.
            if scale == 1.0 {
                x = x.round();
            }
            // Then it is moved just inside where it still sticks out.
            x -= (x + ink.x1 * scale - room_width).max(0.0);
            x += (-(x + ink.x0 * scale)).max(0.0);
            y -= (y + ink.y1 * scale - cell_height).max(0.0);
            y += (-(y + ink.y0 * scale)).max(0.0);
            area = Rect {
                x0: 0.0,
                y0: 0.0,
                x1: room_width,
                y1: cell_height,
            };
        }
        if area.x1 <= area.x0 || area.y1 <= area.y0 {
            return None;
        }
        let (width, height) = ((area.x1 - area.x0) as usize, (area.y1 - area.y0) as usize);

        let mut context = if picture.color {
            // SAFETY: the name of the color space is a constant of CoreGraphics.
            let srgb = CGColorSpace::create_with_name(unsafe { kCGColorSpaceSRGB });
            let space = srgb.unwrap_or_else(CGColorSpace::create_device_rgb);
            let layout = kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little;
            CGContext::create_bitmap_context(None, width, height, 8, width * 4, &space, layout)
        } else {
            let space = CGColorSpace::create_device_gray();
            let layout = kCGImageAlphaOnly;
            let context =
                CGContext::create_bitmap_context(None, width, height, 8, width, &space, layout);
            context.set_gray_fill_color(0.0, 1.0);
            context
        };
        let all = CGRect::new(
            &CGPoint::new(0.0, 0.0),
            &CGSize::new(width as f64, height as f64),
        );
        context.clear_rect(all);
        context.set_allows_font_smoothing(self.thicken);
        context.set_should_smooth_fonts(self.thicken);
        // Glyphs go exactly where they are put: on whole pixels, but for pictures
        // made smaller to fit.
        context.set_allows_font_subpixel_positioning(true);
        context.set_should_subpixel_position_fonts(true);
        context.set_allows_font_subpixel_quantization(false);
        context.set_should_subpixel_quantize_fonts(false);
        context.translate(x - area.x0, y - area.y0);
        context.scale(scale, scale);
        if picture.slanted {
            context.concat_ctm(CGAffineTransform::new(1.0, 0.0, SLANT, 1.0, 0.0, 0.0));
        }
        for run in &picture.runs {
            run.font
                .draw_glyphs(&run.glyphs, &run.positions, context.clone());
        }

        // Only the rows and columns with ink are kept.
        let bytes = if picture.color { 4 } else { 1 };
        let row = context.bytes_per_row();
        let data = context.data();
        let inked = |x: usize, y: usize| data[y * row + x * bytes + bytes - 1] > 0;
        let rows: Vec<usize> = (0..height)
            .filter(|&y| (0..width).any(|x| inked(x, y)))
            .collect();
        let (top, bottom) = (*rows.first()?, *rows.last()?);
        let columns = |x: &usize| (top..=bottom).any(|y| inked(*x, y));
        let left = (0..width).find(columns)?;
        let right = (0..width).rev().find(columns)?;
        let mut kept = Vec::with_capacity((right - left + 1) * (bottom - top + 1) * bytes);
        for y in top..=bottom {
            kept.extend_from_slice(&data[y * row + left * bytes..y * row + (right + 1) * bytes]);
        }
        Some(Bitmap {
            width: (right - left + 1) as u32,
            height: (bottom - top + 1) as u32,
            left: area.x0 as i32 + left as i32,
            top: (cell_height - area.y1) as i32 + top as i32,
            color: picture.color,
            data: kept,
        })
    }
}

impl Picture {
    /// One glyph with the pen at its origin.
    fn of(font: CTFont, glyph: CGGlyph, own: bool, slanted: bool) -> Picture {
        Picture {
            advance: advance(&font, glyph),
            color: colored(&font),
            runs: vec![Run {
                font,
                glyphs: vec![glyph],
                positions: vec![CGPoint::new(0.0, 0.0)],
            }],
            own,
            slanted,
        }
    }

    /// The box around everything that is drawn, from where the pen starts. `None`
    /// when nothing is: a blank.
    fn ink(&self) -> Option<Rect> {
        let mut all: Option<Rect> = None;
        for run in &self.runs {
            for (glyph, position) in run.glyphs.iter().zip(&run.positions) {
                let rect = run
                    .font
                    .get_bounding_rects_for_glyphs(kCTFontOrientationDefault, &[*glyph]);
                let (x, y) = (position.x + rect.origin.x, position.y + rect.origin.y);
                let (width, height) = (rect.size.width, rect.size.height);
                // A blank has an empty box, or none.
                let real = [x, y, width, height].iter().all(|value| value.is_finite());
                if !real || width <= 0.0 || height <= 0.0 {
                    continue;
                }
                let one = Rect {
                    x0: x,
                    y0: y,
                    x1: x + width,
                    y1: y + height,
                };
                all = Some(match all {
                    None => one,
                    Some(all) => Rect {
                        x0: all.x0.min(one.x0),
                        y0: all.y0.min(one.y0),
                        x1: all.x1.max(one.x1),
                        y1: all.y1.max(one.y1),
                    },
                });
            }
        }
        all
    }
}

/// The font CoreText gives for a family and a style. It always gives one.
fn described(family: &str, style: &str, size: f64) -> CTFont {
    // SAFETY: the two names are constants of CoreText that live as long as the
    // process, and not ours to release, which the get rule says.
    let (family_name, style_name) = unsafe {
        (
            CFString::wrap_under_get_rule(kCTFontFamilyNameAttribute),
            CFString::wrap_under_get_rule(kCTFontStyleNameAttribute),
        )
    };
    let attributes: CFDictionary<CFString, CFType> = CFDictionary::from_CFType_pairs(&[
        (family_name, CFString::new(family).as_CFType()),
        (style_name, CFString::new(style).as_CFType()),
    ]);
    ct_font::new_from_descriptor(&font_descriptor::new_from_attributes(&attributes), size)
}

/// The face of an installed family, and whether it is the style asked for. For a
/// family it does not know CoreText answers with another font, and for a style the
/// family does not have with the family's regular face.
fn face(family: &str, style: &str, size: f64) -> Option<(CTFont, bool)> {
    let same = |a: String, b: &str| a.to_lowercase() == b.to_lowercase();
    let font = described(family, style, size);
    same(font.family_name(), family).then(|| {
        let has_style = same(font.style_name(), style);
        (font, has_style)
    })
}

/// The face of the font's family with a trait more, when the family has one. Asked
/// about some fonts of the system, CoreText answers with a font of another family.
fn with_trait(font: &CTFont, traits: CTFontSymbolicTraits) -> Option<CTFont> {
    let found = font.clone_with_symbolic_traits(traits, traits)?;
    (found.family_name() == font.family_name()).then_some(found)
}

/// The cell for a font of `size` pixels.
fn measure(font: &CTFont, size: f64, line_height: f32) -> Metrics {
    // No font is trusted to give sizes out of all proportion to its own.
    let sane = |value: f64| {
        if value.is_finite() {
            value.clamp(0.0, 4.0 * size)
        } else {
            0.0
        }
    };
    let advance = glyph(font, '0').map(|zero| sane(advance(font, zero)));
    let advance = advance
        .filter(|advance| *advance > 0.0)
        .unwrap_or(0.6 * size);
    let descent = sane(font.descent());
    let natural = sane(font.ascent()) + descent + sane(font.leading());

    let cell_width = advance.ceil().max(1.0);
    let cell_height = (natural * f64::from(line_height)).ceil().max(1.0);
    let baseline = ((cell_height - natural) / 2.0 + descent).round();
    let baseline = baseline.clamp(0.0, cell_height);
    let above = cell_height - baseline;
    let thickness = sane(font.underline_thickness());
    let underline_thickness = thickness.round().clamp(1.0, cell_height);
    let below = (sane(-font.underline_position()) - thickness / 2.0)
        .round()
        .max(1.0);
    let underline_position = (above + below).min(cell_height - underline_thickness);
    let strikeout_position = above - (sane(font.x_height()) / 2.0).round();
    Metrics {
        cell_width: cell_width as u32,
        cell_height: cell_height as u32,
        baseline: baseline as u32,
        underline_position: underline_position.max(0.0) as u32,
        underline_thickness: underline_thickness as u32,
        strikeout_position: strikeout_position.clamp(0.0, cell_height - 1.0) as u32,
        stroke: (cell_width / 8.0).round().max(1.0) as u32,
    }
}

/// The font's glyph for a character, when it has one.
fn glyph(font: &CTFont, c: char) -> Option<CGGlyph> {
    let mut units = [0u16; 2];
    let units = c.encode_utf16(&mut units);
    let mut glyphs: [CGGlyph; 2] = [0; 2];
    // SAFETY: both arrays hold as many items as are passed: one or two.
    let found = unsafe {
        font.get_glyphs_for_characters(units.as_ptr(), glyphs.as_mut_ptr(), units.len() as isize)
    };
    (found && glyphs[0] != 0).then_some(glyphs[0])
}

/// How far the pen moves after a glyph.
fn advance(font: &CTFont, glyph: CGGlyph) -> f64 {
    let mut advance = CGSize::new(0.0, 0.0);
    // SAFETY: one glyph is read and one advance written.
    unsafe { font.get_advances_for_glyphs(kCTFontOrientationDefault, &glyph, &mut advance, 1) };
    advance.width
}

fn colored(font: &CTFont) -> bool {
    font.symbolic_traits() & kCTFontColorGlyphsTrait != 0
}

/// The font CoreText suggests for a character that `base` lacks, when there is one.
fn suggested(base: &CTFont, c: char) -> Option<CTFont> {
    let mut text = [0; 4];
    let string = CFString::new(c.encode_utf8(&mut text));
    let whole = CFRange::init(0, c.len_utf16() as isize);
    // SAFETY: the font and the string are alive for the call, and the range is the
    // whole string.
    let font = unsafe {
        CTFontCreateForString(
            base.as_concrete_TypeRef(),
            string.as_concrete_TypeRef(),
            whole,
        )
    };
    if font.is_null() {
        return None;
    }
    // SAFETY: the function creates the font it returns, so it is ours to release,
    // which the create rule says; it is not null.
    let font = unsafe { CTFont::wrap_under_create_rule(font) };
    (font.postscript_name() != LAST_RESORT).then_some(font)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    /// Menlo Regular at 14 with the given fallbacks: on every Mac.
    fn menlo_with(fallback: &[&str]) -> FontConfig {
        FontConfig {
            family: "Menlo".into(),
            style: "Regular".into(),
            fallback: fallback.iter().map(|name| name.to_string()).collect(),
            ..FontConfig::default()
        }
    }

    fn menlo() -> Fonts {
        Fonts::load(&menlo_with(&[]), 1.0).0
    }

    /// Whether CoreText finds the family. Says so on stderr when it does not, for the
    /// test that then has nothing to check.
    fn installed(family: &str) -> bool {
        let config = FontConfig {
            family: family.into(),
            ..menlo_with(&[])
        };
        let found = Fonts::load(&config, 1.0).1.is_none();
        if !found {
            eprintln!("skipped: {family} is not installed");
        }
        found
    }

    fn fira() -> Option<Fonts> {
        installed("Fira Code").then(|| Fonts::load(&Config::default().font, 1.0).0)
    }

    /// How much is drawn: the sum of coverage, of alpha for a picture in color.
    fn ink(bitmap: &Bitmap) -> u64 {
        let step = if bitmap.color { 4 } else { 1 };
        let alpha = bitmap.data.iter().skip(step - 1).step_by(step);
        alpha.map(|&v| u64::from(v)).sum()
    }

    /// The columns a picture covers, counted from the left edge of its first cell.
    fn columns(bitmap: &Bitmap) -> (i32, i32) {
        (bitmap.left, bitmap.left + bitmap.width as i32)
    }

    /// The rows a picture covers, counted from the top of its cell.
    fn rows(bitmap: &Bitmap) -> (i32, i32) {
        (bitmap.top, bitmap.top + bitmap.height as i32)
    }

    #[test]
    fn menlo_14_makes_a_9_by_17_cell() {
        let m = menlo().metrics();
        assert_eq!(
            (m.cell_width, m.cell_height, m.baseline, m.stroke),
            (9, 17, 4, 1)
        );
        assert_eq!(m.underline_thickness, 1);
        assert_eq!((m.underline_position, m.strikeout_position), (14, 9));
    }

    #[test]
    fn fira_code_light_14_makes_a_9_by_18_cell() {
        let Some(fonts) = fira() else { return };
        let m = fonts.metrics();
        assert_eq!((m.cell_width, m.cell_height, m.baseline), (9, 18, 5));
    }

    #[test]
    fn twice_the_scale_is_twice_the_size() {
        let m = Fonts::load(&menlo_with(&[]), 2.0).0.metrics();
        assert_eq!((m.cell_width, m.cell_height, m.stroke), (17, 33, 2));
    }

    #[test]
    fn line_height_adds_room_above_and_below() {
        let config = FontConfig {
            line_height: 1.5,
            ..menlo_with(&[])
        };
        let m = Fonts::load(&config, 1.0).0.metrics();
        assert_eq!((m.cell_width, m.cell_height, m.baseline), (9, 25, 8));
    }

    #[test]
    fn the_smallest_and_the_largest_font_give_a_cell_that_holds_its_lines() {
        for (size, scale, line_height) in [(4.0, 1.0, 0.5), (4.0, 1.0, 1.0), (200.0, 2.0, 3.0)] {
            let config = FontConfig {
                size,
                line_height,
                ..menlo_with(&[])
            };
            let m = Fonts::load(&config, scale).0.metrics();
            assert!(m.cell_width >= 1 && m.cell_height >= 1, "{m:?}");
            assert!(m.baseline <= m.cell_height, "{m:?}");
            assert!(m.underline_thickness >= 1 && m.stroke >= 1, "{m:?}");
            assert!(
                m.underline_position + m.underline_thickness.min(m.cell_height) <= m.cell_height,
                "{m:?}"
            );
            assert!(m.strikeout_position < m.cell_height, "{m:?}");
        }
    }

    #[test]
    fn a_small_font_keeps_its_underline_below_the_baseline() {
        // At this size the font's own distance rounds to nothing.
        let config = FontConfig {
            size: 8.0,
            ..menlo_with(&[])
        };
        let m = Fonts::load(&config, 1.0).0.metrics();
        assert_eq!((m.cell_width, m.cell_height, m.baseline), (5, 10, 2));
        assert_eq!((m.underline_position, m.underline_thickness), (9, 1));
    }

    #[test]
    fn an_unknown_family_falls_back_with_a_sentence_for_the_user() {
        let config = FontConfig {
            family: "No Such Font 123".into(),
            ..FontConfig::default()
        };
        let (fonts, warning) = Fonts::load(&config, 1.0);
        assert_eq!(fonts.metrics().cell_height, 17, "Menlo's cell");
        let warning = warning.expect("a warning");
        assert!(
            warning.contains("No Such Font 123") && warning.contains("Menlo"),
            "{warning}"
        );
        assert!(Fonts::load(&menlo_with(&[]), 1.0).1.is_none());
        let config = FontConfig {
            style: "Nonsense".into(),
            ..menlo_with(&[])
        };
        let (fonts, warning) = Fonts::load(&config, 1.0);
        assert_eq!(fonts.metrics().cell_height, 17);
        let warning = warning.expect("a warning");
        assert!(
            warning.contains("Nonsense") && warning.contains("Menlo"),
            "{warning}"
        );
    }

    #[test]
    fn names_are_found_whatever_their_case() {
        let config = FontConfig {
            family: "menlo".into(),
            style: "regular".into(),
            ..menlo_with(&[])
        };
        let (fonts, warning) = Fonts::load(&config, 1.0);
        assert_eq!(warning, None);
        assert_eq!(fonts.metrics(), menlo().metrics());
    }

    #[test]
    fn a_letter_is_drawn_inside_its_cell() {
        let mut fonts = menlo();
        let m = fonts.metrics();
        let b = fonts.rasterize("M", false, false, 1, 1).expect("a picture");
        assert!(!b.color);
        assert_eq!(b.data.len() as u32, b.width * b.height);
        assert!(
            b.left >= 0
                && b.top >= 0
                && b.left as u32 + b.width <= m.cell_width
                && b.top as u32 + b.height <= m.cell_height
        );
        assert!(b.data.iter().any(|&v| v > 200));
        // It stands on the baseline: the lowest inked row is the last one above it.
        assert_eq!(b.top as u32 + b.height, m.cell_height - m.baseline);
        // Trimmed: ink in the first and last row and column.
        let (w, h) = (b.width as usize, b.height as usize);
        assert!(b.data[..w].iter().any(|&v| v > 0) && b.data[(h - 1) * w..].iter().any(|&v| v > 0));
        assert!((0..h).any(|y| b.data[y * w] > 0) && (0..h).any(|y| b.data[y * w + w - 1] > 0));
    }

    #[test]
    fn a_letter_with_a_tail_reaches_below_the_baseline() {
        let mut fonts = menlo();
        let m = fonts.metrics();
        let b = fonts.rasterize("g", false, false, 1, 1).unwrap();
        assert!(b.top as u32 + b.height > m.cell_height - m.baseline);
        assert!(b.top as u32 + b.height <= m.cell_height);
    }

    #[test]
    fn blanks_have_no_picture() {
        let mut fonts = menlo();
        for text in ["", " ", "\u{a0}", "\u{3000}", "\u{200b}", " \u{200b}"] {
            assert!(
                fonts.rasterize(text, false, false, 1, 1).is_none(),
                "{text:?}"
            );
            assert!(
                fonts.rasterize(text, true, true, 2, 3).is_none(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn bold_is_heavier_and_italic_leans() {
        let mut fonts = menlo();
        let regular = fonts.rasterize("l", false, false, 1, 1).unwrap();
        let bold = fonts.rasterize("l", true, false, 1, 1).unwrap();
        assert!(ink(&bold) * 10 > ink(&regular) * 12);
        let italic = fonts.rasterize("l", false, true, 1, 1).unwrap();
        assert_ne!((italic.width, &italic.data), (regular.width, &regular.data));
        let both = fonts.rasterize("l", true, true, 1, 1).unwrap();
        assert!(ink(&both) * 10 > ink(&italic) * 12);
        assert_ne!((both.width, &both.data), (bold.width, &bold.data));
    }

    #[test]
    fn a_font_without_an_italic_is_slanted() {
        let Some(mut fonts) = fira() else { return };
        let upright = fonts.rasterize("|", false, false, 1, 1).unwrap();
        let slanted = fonts.rasterize("|", false, true, 1, 1).unwrap();
        assert!(
            slanted.width > upright.width,
            "{} > {}",
            slanted.width,
            upright.width
        );
        // It leans to the right: the ink of the top row is to the right of the bottom
        // row's.
        let middle = |b: &Bitmap, row: u32| {
            let row = &b.data[(row * b.width) as usize..][..b.width as usize];
            let weight: f64 = row.iter().map(|&v| f64::from(v)).sum();
            let moment: f64 = row
                .iter()
                .enumerate()
                .map(|(x, &v)| x as f64 * f64::from(v))
                .sum();
            moment / weight
        };
        assert!(middle(&slanted, 0) > middle(&slanted, slanted.height - 1) + 2.0);
        // And the bold one is slanted too.
        let bold = fonts.rasterize("|", true, false, 1, 1).unwrap();
        let bold_slanted = fonts.rasterize("|", true, true, 1, 1).unwrap();
        assert!(bold_slanted.width > bold.width);
    }

    #[test]
    fn a_letter_with_a_mark_is_slanted_as_the_letter_is() {
        // Monaco has no italic face.
        let config = FontConfig {
            family: "Monaco".into(),
            ..menlo_with(&[])
        };
        let mut fonts = Fonts::load(&config, 1.0).0;
        let picture = |fonts: &mut Fonts, text: &str, italic| {
            let b = fonts
                .rasterize(text, false, italic, 1, 1)
                .expect("a picture");
            (b.left, b.top, b.width, b.height, b.data)
        };
        let leaning = picture(&mut fonts, "\u{e9}", true);
        assert_ne!(leaning, picture(&mut fonts, "\u{e9}", false));
        assert_eq!(picture(&mut fonts, "e\u{301}", true), leaning);
    }

    #[test]
    fn a_picture_from_another_font_is_never_slanted() {
        // Monaco has no italic face, and no emoji.
        let config = FontConfig {
            family: "Monaco".into(),
            ..menlo_with(&[])
        };
        let mut fonts = Fonts::load(&config, 1.0).0;
        for text in ["\u{1f600}", "\u{26a0}\u{fe0f}", "\u{4e2d}"] {
            let upright = fonts
                .rasterize(text, false, false, 2, 2)
                .expect("a picture");
            let italic = fonts.rasterize(text, false, true, 2, 2).expect("a picture");
            assert_eq!(
                (italic.left, italic.width, italic.data),
                (upright.left, upright.width, upright.data),
                "{text}"
            );
        }
    }

    #[test]
    fn a_fallback_comes_in_the_configured_style_when_it_has_it() {
        if !installed("Arial") {
            return;
        }
        // A letter Menlo lacks, in Arial and in Arial Bold.
        let bold = FontConfig {
            style: "Bold".into(),
            ..menlo_with(&["Arial"])
        };
        let (mut bold, warning) = Fonts::load(&bold, 1.0);
        assert_eq!(warning, None);
        let heavy = bold
            .rasterize("\u{24b}", false, false, 1, 1)
            .expect("a picture");
        let mut regular = Fonts::load(&menlo_with(&["Arial"]), 1.0).0;
        let light = regular
            .rasterize("\u{24b}", false, false, 1, 1)
            .expect("a picture");
        assert!(
            ink(&heavy) * 10 > ink(&light) * 11,
            "{} against {}",
            ink(&heavy),
            ink(&light)
        );
        // Monaco has one style, which is then the one used.
        let plain = FontConfig {
            style: "Bold".into(),
            ..menlo_with(&["Monaco"])
        };
        let (mut plain, warning) = Fonts::load(&plain, 1.0);
        assert_eq!(warning, None);
        assert!(plain.rasterize("\u{1fa}", false, false, 1, 1).is_some());
    }

    #[test]
    fn light_faces_get_extra_weight_only_at_one_pixel_per_point() {
        let mut config = FontConfig::default();
        assert!(Fonts::load(&config, 1.).0.thicken);
        assert!(!Fonts::load(&config, 2.).0.thicken);
        config.thicken = Some(false);
        assert!(!Fonts::load(&config, 1.).0.thicken);
        config.thicken = Some(true);
        assert!(Fonts::load(&config, 2.).0.thicken);
        config.thicken = None;
        config.style = "Regular".into();
        assert!(!Fonts::load(&config, 1.).0.thicken);
    }

    #[test]
    fn thicken_makes_strokes_heavier() {
        let thin = menlo().rasterize("e", false, false, 1, 1).unwrap();
        let config = FontConfig {
            thicken: Some(true),
            ..menlo_with(&[])
        };
        let thick = Fonts::load(&config, 1.0)
            .0
            .rasterize("e", false, false, 1, 1);
        assert!(ink(&thick.unwrap()) > ink(&thin));
    }

    #[test]
    fn a_character_the_font_lacks_comes_from_another() {
        let mut fonts = menlo();
        assert!(fonts.has('a') && !fonts.has('中'));
        let b = fonts
            .rasterize("中", false, false, 2, 2)
            .expect("a fallback font has it");
        assert!(
            !b.color && b.width > 9 && b.left >= 2 && b.left as u32 + b.width <= 16,
            "centred in its two cells: {}+{}",
            b.left,
            b.width
        );
    }

    #[test]
    fn a_character_from_another_font_is_bold_when_that_font_can() {
        let mut fonts = menlo();
        let regular = fonts.rasterize("中", false, false, 2, 2).unwrap();
        let bold = fonts.rasterize("中", true, false, 2, 2).unwrap();
        assert!(
            ink(&bold) * 10 > ink(&regular) * 11,
            "{} against {}",
            ink(&bold),
            ink(&regular)
        );
    }

    #[test]
    fn a_face_that_lacks_a_character_leaves_it_to_the_regular_face() {
        // Menlo's bold face has no lines for boxes, and its italic face no star.
        let mut fonts = menlo();
        let picture = |fonts: &mut Fonts, text: &str, bold, italic| {
            let b = fonts
                .rasterize(text, bold, italic, 1, 1)
                .expect("a picture");
            (b.left, b.top, b.width, b.height, b.data)
        };
        let line = picture(&mut fonts, "\u{2500}", false, false);
        assert_eq!(picture(&mut fonts, "\u{2500}", true, false), line);
        // In italics the regular face is slanted, as for a family without italics.
        let star = picture(&mut fonts, "\u{2605}", false, false);
        let leaning = picture(&mut fonts, "\u{2605}", false, true);
        assert_eq!((leaning.1, leaning.3), (star.1, star.3), "the same rows");
        assert_ne!(leaning.4, star.4);
        assert_eq!(picture(&mut fonts, "\u{2605}", true, true), leaning);
    }

    #[test]
    fn bold_is_never_a_face_of_another_family() {
        // For this font of the system CoreText answers the question for its bold
        // face with Times New Roman.
        if !installed(".New York") {
            return;
        }
        let picture = |fonts: &mut Fonts, text: &str, bold| {
            let b = fonts.rasterize(text, bold, false, 1, 1).expect("a picture");
            (b.left, b.top, b.width, b.height, b.data)
        };
        let own = FontConfig {
            family: ".New York".into(),
            ..menlo_with(&[])
        };
        let mut own = Fonts::load(&own, 1.0).0;
        assert_eq!(picture(&mut own, "R", true), picture(&mut own, "R", false));
        // A Cyrillic letter Menlo lacks, which Times New Roman has too.
        let mut fonts = Fonts::load(&menlo_with(&[".New York"]), 1.0).0;
        assert!(!fonts.has('\u{4fa}'));
        assert_eq!(
            picture(&mut fonts, "\u{4fa}", true),
            picture(&mut fonts, "\u{4fa}", false)
        );
    }

    #[test]
    fn a_bold_face_of_another_font_that_lacks_the_character_is_not_used() {
        // The bold face of this font has fewer of the Canadian syllabics.
        if !installed("Euphemia UCAS") {
            return;
        }
        let mut fonts = Fonts::load(&menlo_with(&["Euphemia UCAS"]), 1.0).0;
        let regular = fonts
            .rasterize("\u{1400}", false, false, 1, 1)
            .expect("a picture");
        let bold = fonts
            .rasterize("\u{1400}", true, false, 1, 1)
            .expect("a picture");
        assert_eq!(
            (bold.width, bold.height, bold.data),
            (regular.width, regular.height, regular.data)
        );
        let regular = fonts
            .rasterize("\u{1401}", false, false, 1, 1)
            .expect("a picture");
        let bold = fonts
            .rasterize("\u{1401}", true, false, 1, 1)
            .expect("a picture");
        assert!(
            ink(&bold) * 10 > ink(&regular) * 11,
            "{} against {}",
            ink(&bold),
            ink(&regular)
        );
    }

    #[test]
    fn an_emoji_comes_in_color_and_fits_two_cells() {
        let mut fonts = menlo();
        let b = fonts.rasterize("😀", false, false, 2, 2).expect("an emoji");
        assert!(b.color);
        assert_eq!(b.data.len() as u32, b.width * b.height * 4);
        assert!(
            b.left >= 0
                && b.left as u32 + b.width <= 18
                && b.top >= 0
                && b.top as u32 + b.height <= 17
        );
        assert!(
            b.width >= 14,
            "nearly as wide as its two cells: {}",
            b.width
        );
        // Premultiplied: no color is stronger than its alpha.
        assert!(
            b.data
                .chunks(4)
                .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3])
        );
        // A grinning face is mostly yellow: more red than blue.
        let sum = |channel: usize| -> u64 { b.data.chunks(4).map(|p| u64::from(p[channel])).sum() };
        assert!(
            sum(2) > sum(0) * 2,
            "red {} against blue {}",
            sum(2),
            sum(0)
        );
        // Bold and italic change nothing about it.
        let styled = fonts.rasterize("😀", true, true, 2, 2).unwrap();
        assert_eq!(
            (styled.width, styled.height, styled.data),
            (b.width, b.height, b.data)
        );

        let one = fonts.rasterize("😀", false, false, 1, 1).expect("an emoji");
        assert!(
            one.left >= 0 && one.left as u32 + one.width <= 9,
            "squeezed into one cell when that is all there is"
        );
        // "Warning sign" is a narrow character that turns into an emoji with its
        // variation selector.
        let spare = fonts
            .rasterize("\u{26a0}\u{fe0f}", false, false, 1, 2)
            .expect("an emoji");
        assert!(
            spare.color
                && spare.left >= 0
                && spare.left as u32 + spare.width > 9
                && spare.left as u32 + spare.width <= 18,
            "it uses the free cell"
        );
        let tight = fonts
            .rasterize("\u{26a0}\u{fe0f}", false, false, 1, 1)
            .expect("an emoji");
        assert!(tight.color && tight.left >= 0 && tight.left as u32 + tight.width <= 9);
    }

    #[test]
    fn a_wide_symbol_is_drawn_at_its_size_when_the_next_cell_is_free() {
        // A large circle: the font that has it draws it nearly two cells wide.
        let mut fonts = menlo();
        let free = fonts
            .rasterize("\u{2b24}", false, false, 1, 2)
            .expect("a picture");
        let tight = fonts
            .rasterize("\u{2b24}", false, false, 1, 1)
            .expect("a picture");
        assert!(
            columns(&free).0 >= 0 && columns(&free).1 > 9 && columns(&free).1 <= 18,
            "{:?}",
            columns(&free)
        );
        assert!(
            columns(&tight).0 >= 0 && columns(&tight).1 <= 9,
            "{:?}",
            columns(&tight)
        );
        assert!(tight.width >= 8, "as wide as its cell: {}", tight.width);
        assert!(tight.width < free.width && tight.height < free.height);
        for b in [&free, &tight] {
            assert!(rows(b).0 >= 0 && rows(b).1 <= 17, "{:?}", rows(b));
        }
    }

    #[test]
    fn a_narrow_symbol_from_a_font_made_for_wide_cells_stays_in_its_cell() {
        // The corner Claude Code puts before a tool's result. The font that has it
        // is a Japanese one, which draws it in the right half of a square as wide as
        // two cells nearly: where the font puts it, it would straddle two cells.
        let mut fonts = menlo();
        let free = fonts
            .rasterize("\u{23bf}", false, false, 1, 2)
            .expect("a picture");
        let tight = fonts
            .rasterize("\u{23bf}", false, false, 1, 1)
            .expect("a picture");
        assert!(
            columns(&free).0 >= 0 && columns(&free).1 <= 9,
            "{:?}",
            columns(&free)
        );
        assert_eq!(
            (columns(&free), rows(&free), &free.data),
            (columns(&tight), rows(&tight), &tight.data),
            "a free cell changes nothing for it"
        );
        assert!(
            free.width >= 6 && free.height >= 10,
            "at its own size: {}x{}",
            free.width,
            free.height
        );
        // In the middle: as much room to its left as to its right, to a pixel.
        let (left, right) = (columns(&free).0, 9 - columns(&free).1);
        assert!((left - right).abs() <= 1, "{left} and {right}");
    }

    #[test]
    fn a_long_text_is_drawn_as_its_first_character() {
        let mut fonts = menlo();
        let alone = fonts.rasterize("a", false, false, 1, 1).unwrap();
        let long = "a".repeat(MAX_TEXT + 1);
        let drawn = fonts.rasterize(&long, false, false, 1, 1).unwrap();
        assert_eq!(
            (drawn.width, drawn.height, drawn.data),
            (alone.width, alone.height, alone.data)
        );
    }

    #[test]
    fn the_configured_fallback_is_asked_before_the_system() {
        if !installed("FiraCode Nerd Font") {
            return;
        }
        let config = menlo_with(&["No Such Font 123", "FiraCode Nerd Font"]);
        let (mut with, warning) = Fonts::load(&config, 1.0);
        assert!(
            warning.is_none(),
            "a fallback that is not installed is passed over in silence"
        );
        assert!(with.rasterize("\u{f115}", false, false, 1, 1).is_some());
        assert!(
            menlo().rasterize("\u{f115}", false, false, 1, 1).is_none(),
            "without it no font has the icon"
        );
        // A power symbol: a font of the system has it too, and is not asked.
        let name = |fonts: &mut Fonts| fonts.other('\u{23fb}').map(|font| font.postscript_name());
        let configured = name(&mut with).expect("the configured fallback has it");
        assert!(configured.starts_with("FiraCode"), "{configured}");
        let system = name(&mut menlo()).expect("a font of the system has it");
        assert!(!system.starts_with("FiraCode"), "{system}");
    }

    #[test]
    fn a_picture_from_another_font_at_its_own_size_is_as_sharp_as_in_that_font() {
        if !installed("FiraCode Nerd Font") {
            return;
        }
        // As the configured font it is drawn at the cell's left edge; as a fallback its
        // place is worked out, and comes out on whole pixels.
        let own = FontConfig {
            family: "FiraCode Nerd Font".into(),
            ..menlo_with(&[])
        };
        let own = Fonts::load(&own, 1.0)
            .0
            .rasterize("\u{f115}", false, false, 1, 2);
        let own = own.unwrap();
        let mut fonts = Fonts::load(&menlo_with(&["FiraCode Nerd Font"]), 1.0).0;
        let other = fonts.rasterize("\u{f115}", false, false, 1, 2).unwrap();
        assert_eq!(
            (other.left, other.width, other.height, other.data),
            (own.left, own.width, own.height, own.data)
        );
    }

    #[test]
    fn an_icon_wider_than_its_cell_uses_the_free_cell_or_shrinks() {
        if !installed("FiraCode Nerd Font") {
            return;
        }
        let mut fonts = Fonts::load(&menlo_with(&["FiraCode Nerd Font"]), 1.0).0;
        let free = fonts.rasterize("\u{f115}", false, false, 1, 2).unwrap();
        assert!(
            free.left >= 0
                && free.left as u32 + free.width > 9
                && free.left as u32 + free.width <= 18,
            "{}+{}",
            free.left,
            free.width
        );
        let tight = fonts.rasterize("\u{f115}", false, false, 1, 1).unwrap();
        assert_eq!(
            columns(&tight),
            (0, 9),
            "moved to the left edge, not cut off"
        );
        assert!(
            tight.left >= 0 && tight.left as u32 + tight.width <= 9,
            "{}+{}",
            tight.left,
            tight.width
        );
        assert!(tight.height < free.height, "drawn smaller, not cut off");
        assert!(tight.width >= 8, "as wide as its cell: {}", tight.width);
    }

    #[test]
    fn a_character_no_font_has_is_left_blank() {
        let mut fonts = menlo();
        for text in ["\u{378}", "\u{10fffd}", "\u{ffff}", "\u{e000}"] {
            assert!(
                fonts.rasterize(text, false, false, 1, 1).is_none(),
                "{text:?}"
            );
            assert!(
                fonts.rasterize(text, true, true, 2, 2).is_none(),
                "{text:?}"
            );
        }
        // With a character that can be drawn, the one that cannot is left out.
        let alone = fonts.rasterize("a", false, false, 1, 1).unwrap();
        let with = fonts.rasterize("a\u{378}", false, false, 1, 1).unwrap();
        assert_eq!(
            (with.width, with.height, with.data),
            (alone.width, alone.height, alone.data)
        );
    }

    #[test]
    fn fallback_answers_are_not_remembered_without_limit() {
        let mut fonts = menlo();
        for c in '\u{e000}'..='\u{f8ff}' {
            let _ = fonts.rasterize(c.encode_utf8(&mut [0; 4]), false, false, 1, 1);
        }
        assert!(
            fonts.remembered() > 0 && fonts.remembered() <= MAX_REMEMBERED,
            "{}",
            fonts.remembered()
        );
        assert!(
            fonts.rasterize("中", false, false, 2, 2).is_some(),
            "and it still finds fonts"
        );
    }

    #[test]
    fn a_fallback_is_looked_up_once_for_a_character() {
        let mut fonts = menlo();
        assert_eq!(fonts.remembered(), 0);
        let first = fonts.rasterize("中", false, false, 2, 2).unwrap();
        assert_eq!(fonts.remembered(), 1);
        let again = fonts.rasterize("中", true, false, 2, 2).unwrap();
        assert_eq!(fonts.remembered(), 1);
        assert_eq!((first.color, again.color), (false, false));
        // Characters of the configured font need no remembering.
        fonts.rasterize("a", false, false, 1, 1).unwrap();
        assert_eq!(fonts.remembered(), 1);
    }

    #[test]
    fn combining_marks_are_drawn_with_their_base() {
        let mut fonts = menlo();
        let plain = fonts.rasterize("e", false, false, 1, 1).unwrap();
        let accented = fonts.rasterize("e\u{301}", false, false, 1, 1).unwrap();
        assert!(accented.top < plain.top, "the accent sits above the letter");
        let composed = fonts.rasterize("é", false, false, 1, 1).unwrap();
        assert_eq!(
            (accented.top, accented.height, accented.data),
            (composed.top, composed.height, composed.data)
        );
    }

    #[test]
    fn a_glyph_taller_than_the_cell_is_scaled_to_fit() {
        let config = FontConfig {
            line_height: 0.5,
            ..menlo_with(&[])
        };
        let mut fonts = Fonts::load(&config, 1.0).0;
        let m = fonts.metrics();
        for (text, cells) in [("😀", 2), ("中", 2), ("\u{23fa}", 1)] {
            let b = fonts
                .rasterize(text, false, false, cells, cells)
                .expect(text);
            assert!(
                b.top >= 0 && b.top as u32 + b.height <= m.cell_height,
                "{text}: rows {}..{}",
                b.top,
                b.top as u32 + b.height
            );
            assert!(
                b.left >= 0 && b.left as u32 + b.width <= m.cell_width * cells,
                "{text}"
            );
            assert!(
                b.height + 1 >= m.cell_height,
                "{text} fills the height: {}",
                b.height
            );
            // Made smaller, not cut off: it keeps its shape.
            assert!(b.width <= b.height + 1, "{text}: {}x{}", b.width, b.height);
        }
        // What had to shrink fills the height to the pixel.
        for text in ["😀", "中"] {
            let b = fonts.rasterize(text, false, false, 2, 2).unwrap();
            assert_eq!((b.top, b.height), (0, m.cell_height), "{text}");
        }
    }

    #[test]
    fn a_picture_from_another_font_that_sticks_out_is_moved_inside() {
        // Monaco has two letters Menlo lacks, at Menlo's size. Its capital A with a
        // ring and an accent is nearly as tall as the cell and would stand four
        // pixels too high; its b with a tilde through it starts left of where the
        // pen is put.
        let mut fonts = Fonts::load(&menlo_with(&["Monaco"]), 1.0).0;
        assert!(!fonts.has('\u{1fa}') && !fonts.has('\u{1d6c}'));
        let tall = fonts
            .rasterize("\u{1fa}", false, false, 1, 1)
            .expect("a picture");
        assert_eq!(rows(&tall), (0, 17), "moved down, not cut off");
        let wide = fonts
            .rasterize("\u{1d6c}", false, false, 1, 1)
            .expect("a picture");
        assert_eq!(columns(&wide), (0, 9), "moved right, not cut off");
        // A letter that fits is left where its font puts it: on the baseline.
        let fits = fonts
            .rasterize("\u{1d71}", false, false, 1, 1)
            .expect("a picture");
        let own = FontConfig {
            family: "Monaco".into(),
            ..menlo_with(&[])
        };
        let mut own = Fonts::load(&own, 1.0).0;
        let (theirs, there) = (
            own.metrics(),
            own.rasterize("\u{1d71}", false, false, 1, 1).unwrap(),
        );
        let bottom = |m: Metrics, b: &Bitmap| (m.cell_height - m.baseline) as i32 - rows(b).1;
        assert_eq!(bottom(fonts.metrics(), &fits), bottom(theirs, &there));
    }

    #[test]
    fn a_picture_of_the_configured_font_stays_within_a_cell_around_its_own() {
        // A program can put fifteen accents on a letter. Menlo sets those it cannot
        // put on the letter side by side: fourteen cells of them.
        let mut fonts = menlo();
        let accents = format!("a{}", "\u{301}".repeat(15));
        let b = fonts
            .rasterize(&accents, false, false, 1, 1)
            .expect("a picture");
        assert!(
            columns(&b).0 >= 0 && columns(&b).1 > 9 && columns(&b).1 <= 18,
            "{:?}",
            columns(&b)
        );
        let b = fonts
            .rasterize(&accents, false, false, 1, 2)
            .expect("a picture");
        assert!(
            columns(&b).1 > 18 && columns(&b).1 <= 27,
            "{:?}",
            columns(&b)
        );

        // Arial stacks them: two cells and a half upwards, or downwards.
        if installed("Arial") {
            let config = FontConfig {
                family: "Arial".into(),
                ..menlo_with(&[])
            };
            let mut fonts = Fonts::load(&config, 1.0).0;
            let height = fonts.metrics().cell_height as i32;
            let b = fonts
                .rasterize(&accents, false, false, 1, 1)
                .expect("a picture");
            assert_eq!(rows(&b).0, -height, "one cell above its own");
            assert!(rows(&b).1 <= height, "{:?}", rows(&b));
            let dots = format!("a{}", "\u{323}".repeat(15));
            let b = fonts
                .rasterize(&dots, false, false, 1, 1)
                .expect("a picture");
            assert_eq!(rows(&b).1, 2 * height, "one cell below its own");
            assert!(rows(&b).0 >= 0, "{:?}", rows(&b));
        }
        // Zapfino's f starts a cell and a half to the left of its place.
        if installed("Zapfino") {
            let config = FontConfig {
                family: "Zapfino".into(),
                ..menlo_with(&[])
            };
            let mut fonts = Fonts::load(&config, 1.0).0;
            let width = fonts.metrics().cell_width as i32;
            let b = fonts.rasterize("f", false, false, 1, 1).expect("a picture");
            assert_eq!(columns(&b).0, -width, "one cell to the left of its own");
        }
    }

    #[test]
    fn a_picture_gets_no_more_room_than_the_cell_after_its_own() {
        // A character takes one cell or two, and its picture one more at most,
        // whatever is asked for.
        let mut fonts = menlo();
        let picture = |fonts: &mut Fonts, text: &str, cells, room| {
            let b = fonts
                .rasterize(text, false, false, cells, room)
                .expect("a picture");
            (b.left, b.top, b.width, b.height, b.data)
        };
        for text in ["😀", "\u{2b24}", "M"] {
            let most = picture(&mut fonts, text, 2, 3);
            assert_eq!(
                picture(&mut fonts, text, u32::MAX, u32::MAX),
                most,
                "{text}"
            );
            assert_eq!(picture(&mut fonts, text, 2, u32::MAX), most, "{text}");
            let least = picture(&mut fonts, text, 1, 1);
            assert_eq!(picture(&mut fonts, text, 0, 0), least, "{text}");
            assert_eq!(picture(&mut fonts, text, 1, 0), least, "{text}");
        }
    }

    #[test]
    fn the_same_question_gets_the_same_answer() {
        let mut fonts = menlo();
        let first = fonts.rasterize("g", false, false, 1, 1).unwrap();
        let again = fonts.rasterize("g", false, false, 1, 1).unwrap();
        assert_eq!(
            (first.width, first.height, first.left, first.top, first.data),
            (again.width, again.height, again.left, again.top, again.data)
        );
    }

    #[test]
    fn fonts_can_be_loaded_on_one_thread_and_used_on_another() {
        fn sendable<T: Send>(_: &T) {}
        sendable(&menlo());
    }
}

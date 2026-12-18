//! Glyph pictures, drawn once and kept in two atlases.

use std::collections::{HashMap, HashSet};

use super::atlas::Atlas;
use super::font::{Bitmap, Fonts, Metrics};
use super::sprite;

/// How a character is styled, as far as its picture goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
}

/// A picture in an atlas: where it is there, and where it goes, counted from the top
/// left corner of its character's first cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub left: i16,
    pub top: i16,
    /// In the atlas of pictures in color, not the one of masks.
    pub color: bool,
}

/// Where the pictures of characters come from.
pub trait GlyphSource {
    /// The glyph for `c`, or for `cluster` when other characters combine with it.
    /// `cells` and `room` are those of `Fonts::rasterize`. `None` when there is
    /// nothing to draw.
    fn glyph(
        &mut self,
        c: char,
        cluster: Option<&str>,
        style: Style,
        cells: u8,
        room: u8,
    ) -> Option<Glyph>;
}

/// Pixels for an atlas: a mask of one byte a pixel, or with `color` four.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub color: bool,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// How many characters and clusters are remembered as having nothing to draw, at
/// most. A program can print every character there is.
pub const MAX_BLANKS: usize = 16_384;
/// How many pictures are remembered at most: small ones would fit an atlas by the
/// million.
pub const MAX_GLYPHS: usize = 65_536;
/// The largest texture there is, in pixels a side.
const MAX_ATLAS: u32 = 16_384;

/// Draws every glyph once and remembers where in its atlas it is.
pub struct GlyphCache {
    fonts: Fonts,
    masks: Atlas,
    colors: Atlas,
    /// No atlas grows larger than this.
    largest: u32,
    pictures: HashMap<Key, Glyph>,
    /// What has nothing to draw.
    blanks: HashSet<Key>,
    /// How many pictures are remembered at most.
    limit: usize,
    uploads: Vec<Upload>,
    started_over: bool,
}

/// What a picture is of. `cells` and `room` are zero where they change nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    c: char,
    cluster: Option<Box<str>>,
    style: Style,
    cells: u8,
    room: u8,
}

impl GlyphCache {
    /// A cache whose atlas of masks starts 1024 pixels square and whose atlas of
    /// pictures in color 512; each doubles when it is full, up to 4096.
    pub fn new(fonts: Fonts) -> GlyphCache {
        GlyphCache::sized(fonts, 1024, 512, 4096)
    }

    /// A cache whose atlases both start `first` pixels square and stop growing at
    /// `largest`.
    pub fn with_atlas_sizes(fonts: Fonts, first: u32, largest: u32) -> GlyphCache {
        let largest = largest.clamp(1, MAX_ATLAS);
        let first = first.clamp(1, largest);
        GlyphCache::sized(fonts, first, first, largest)
    }

    fn sized(fonts: Fonts, masks: u32, colors: u32, largest: u32) -> GlyphCache {
        GlyphCache {
            fonts,
            masks: Atlas::new(masks),
            colors: Atlas::new(colors),
            largest,
            pictures: HashMap::new(),
            blanks: HashSet::new(),
            limit: MAX_GLYPHS,
            uploads: Vec::new(),
            started_over: false,
        }
    }

    pub fn metrics(&self) -> Metrics {
        self.fonts.metrics()
    }

    /// The sizes of the atlas of masks and of the atlas of pictures in color.
    pub fn atlas_sizes(&self) -> (u32, u32) {
        (self.masks.size(), self.colors.size())
    }

    pub fn begin_frame(&mut self) {
        self.started_over = false;
    }

    /// Whether the atlases were emptied since the frame began: glyphs handed out
    /// before that are no longer where they say.
    pub fn started_over(&self) -> bool {
        self.started_over
    }

    /// The pictures drawn since the last call, to be copied into the atlases.
    pub fn take_uploads(&mut self) -> Vec<Upload> {
        std::mem::take(&mut self.uploads)
    }

    /// How many answers of "nothing to draw" are remembered.
    #[cfg(test)]
    fn blanks(&self) -> usize {
        self.blanks.len()
    }

    /// What is remembered for a key: a glyph, nothing to draw, or no answer yet.
    fn known(&self, key: &Key) -> Option<Option<Glyph>> {
        match self.pictures.get(key) {
            Some(glyph) => Some(Some(*glyph)),
            None => self.blanks.contains(key).then_some(None),
        }
    }

    fn atlas(&mut self, color: bool) -> &mut Atlas {
        if color {
            &mut self.colors
        } else {
            &mut self.masks
        }
    }

    /// Puts a picture into its atlas and remembers it under its key.
    fn keep(&mut self, key: Key, bitmap: Option<Bitmap>) -> Option<Glyph> {
        let largest = self.largest;
        let fits = |bitmap: &Bitmap| bitmap.width <= largest && bitmap.height <= largest;
        let Some(bitmap) = bitmap.filter(fits) else {
            // Nothing to draw, now or ever.
            if self.blanks.len() >= MAX_BLANKS {
                self.blanks.clear();
            }
            self.blanks.insert(key);
            return None;
        };
        let (width, height, color) = (bitmap.width, bitmap.height, bitmap.color);
        let full = self.pictures.len() >= self.limit;
        let mut place = if full {
            None
        } else {
            self.atlas(color).place(width, height)
        };
        if place.is_none() {
            // One fresh start a frame: a frame that does not fit an empty atlas
            // goes without some of its glyphs.
            if self.started_over {
                return None;
            }
            if !full {
                self.grow(color, width.max(height));
            }
            self.masks.clear();
            self.colors.clear();
            self.pictures.clear();
            self.uploads.clear();
            self.started_over = true;
            place = self.atlas(color).place(width, height);
        }
        let (x, y) = place?;
        let near = |from_cell: i32| from_cell.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        let glyph = Glyph {
            x: x as u16,
            y: y as u16,
            width: width as u16,
            height: height as u16,
            left: near(bitmap.left),
            top: near(bitmap.top),
            color,
        };
        self.uploads.push(Upload {
            color,
            x,
            y,
            width,
            height,
            data: bitmap.data,
        });
        self.pictures.insert(key, glyph);
        Some(glyph)
    }

    /// Doubles an atlas that is not as large as it may be, and goes on doubling it
    /// while a picture `needed` pixels a side is too large for it.
    fn grow(&mut self, color: bool, needed: u32) {
        let largest = self.largest;
        let atlas = self.atlas(color);
        let mut size = atlas.size();
        if size < largest {
            size = size.saturating_mul(2).min(largest);
        }
        while size < needed && size < largest {
            size = size.saturating_mul(2).min(largest);
        }
        *atlas = Atlas::new(size);
    }
}

impl GlyphSource for GlyphCache {
    fn glyph(
        &mut self,
        c: char,
        cluster: Option<&str>,
        style: Style,
        cells: u8,
        room: u8,
    ) -> Option<Glyph> {
        if sprite::draws(c) {
            // One picture in every style. What combines with a line is left out:
            // with it the line would come from a font, and no longer meet the next.
            let key = Key {
                c,
                cluster: None,
                style: Style::default(),
                cells: 0,
                room: 0,
            };
            if let Some(known) = self.known(&key) {
                return known;
            }
            let m = self.fonts.metrics();
            let mask = sprite::sprite(c, m.cell_width, m.cell_height, m.stroke);
            let bitmap = mask.map(|data| Bitmap {
                width: m.cell_width,
                height: m.cell_height,
                left: 0,
                top: 0,
                color: false,
                data,
            });
            return self.keep(key, bitmap);
        }

        let cells = cells.clamp(1, 2);
        let room = room.clamp(cells, cells + 1);
        // A character the configured font has looks the same whatever its room.
        let any = Key {
            c,
            cluster: None,
            style,
            cells: 0,
            room: 0,
        };
        if cluster.is_none() {
            if let Some(known) = self.known(&any) {
                return known;
            }
        }
        let exact = Key {
            c,
            cluster: cluster.map(Box::from),
            style,
            cells,
            room,
        };
        if let Some(known) = self.known(&exact) {
            return known;
        }
        let mut one = [0; 4];
        let text: &str = match cluster {
            Some(cluster) => cluster,
            None => c.encode_utf8(&mut one),
        };
        let (bold, italic) = (style.bold, style.italic);
        let bitmap = self
            .fonts
            .rasterize(text, bold, italic, cells.into(), room.into());
        let own = cluster.is_none() && self.fonts.has(c);
        self.keep(if own { any } else { exact }, bitmap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FontConfig;

    fn menlo() -> Fonts {
        let config = FontConfig {
            family: "Menlo".into(),
            style: "Regular".into(),
            fallback: vec![],
            ..FontConfig::default()
        };
        Fonts::load(&config, 1.0).0
    }

    fn cache() -> GlyphCache {
        GlyphCache::new(menlo())
    }

    const PLAIN: Style = Style {
        bold: false,
        italic: false,
    };

    /// What a GPU would hold: the two atlases as pixels.
    #[derive(Default)]
    struct Texture {
        sizes: (u32, u32),
        masks: Vec<u8>,
        colors: Vec<u8>,
    }

    impl Texture {
        /// Follows the cache: an atlas whose size changed starts empty at its new
        /// size, then every picture waiting to be uploaded is copied in.
        fn apply(&mut self, cache: &mut GlyphCache) {
            let sizes = cache.atlas_sizes();
            if sizes.0 != self.sizes.0 {
                self.masks = vec![0; (sizes.0 * sizes.0) as usize];
            }
            if sizes.1 != self.sizes.1 {
                self.colors = vec![0; (sizes.1 * sizes.1 * 4) as usize];
            }
            self.sizes = sizes;
            for upload in cache.take_uploads() {
                let (pixels, size, bytes) = if upload.color {
                    (&mut self.colors, sizes.1, 4)
                } else {
                    (&mut self.masks, sizes.0, 1)
                };
                assert!(
                    upload.x + upload.width <= size && upload.y + upload.height <= size,
                    "an upload outside its atlas"
                );
                let row = upload.width as usize * bytes;
                assert_eq!(upload.data.len(), row * upload.height as usize);
                for y in 0..upload.height as usize {
                    let at = ((upload.y as usize + y) * size as usize + upload.x as usize) * bytes;
                    pixels[at..at + row].copy_from_slice(&upload.data[y * row..(y + 1) * row]);
                }
            }
        }

        /// The pixels of a glyph, row after row.
        fn cut(&self, glyph: Glyph) -> Vec<u8> {
            let (pixels, size, bytes) = if glyph.color {
                (&self.colors, self.sizes.1, 4)
            } else {
                (&self.masks, self.sizes.0, 1)
            };
            let row = glyph.width as usize * bytes;
            let mut cut = Vec::new();
            for y in 0..glyph.height as usize {
                let at = ((glyph.y as usize + y) * size as usize + glyph.x as usize) * bytes;
                cut.extend_from_slice(&pixels[at..at + row]);
            }
            cut
        }
    }

    #[test]
    fn the_same_glyph_is_drawn_once() {
        let mut cache = cache();
        let first = cache.glyph('a', None, PLAIN, 1, 1).expect("a glyph");
        assert_eq!(cache.glyph('a', None, PLAIN, 1, 1), Some(first));
        assert_eq!(cache.take_uploads().len(), 1);
        assert!(cache.take_uploads().is_empty());
    }

    #[test]
    fn each_style_has_its_own_picture() {
        let mut cache = cache();
        let regular = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        let bold = Style {
            bold: true,
            italic: false,
        };
        let bold = cache.glyph('a', None, bold, 1, 1).unwrap();
        assert_ne!((regular.x, regular.y), (bold.x, bold.y));
        let italic = Style {
            bold: false,
            italic: true,
        };
        let italic = cache.glyph('a', None, italic, 1, 1).unwrap();
        assert_ne!((italic.x, italic.y), (regular.x, regular.y));
        assert_ne!((italic.x, italic.y), (bold.x, bold.y));
        assert_eq!(cache.take_uploads().len(), 3);
    }

    #[test]
    fn the_atlas_holds_what_the_font_drew() {
        let mut cache = cache();
        let mut texture = Texture::default();
        // A letter with a tail, and a bar in the middle of its cell.
        for (c, bold, italic) in [('g', false, false), ('|', false, false), ('g', true, true)] {
            let glyph = cache.glyph(c, None, Style { bold, italic }, 1, 1).unwrap();
            texture.apply(&mut cache);
            let drawn = menlo()
                .rasterize(&c.to_string(), bold, italic, 1, 1)
                .unwrap();
            assert_eq!(
                (
                    glyph.width as u32,
                    glyph.height as u32,
                    glyph.left as i32,
                    glyph.top as i32
                ),
                (drawn.width, drawn.height, drawn.left, drawn.top),
                "{c:?}"
            );
            assert!(c != '|' || glyph.left > 2, "{}", glyph.left);
            assert_eq!(texture.cut(glyph), drawn.data, "{c:?}");
        }
    }

    #[test]
    fn box_characters_come_from_sprites() {
        let mut cache = cache();
        let style = Style {
            bold: true,
            italic: true,
        };
        let glyph = cache.glyph('─', None, style, 1, 1).unwrap();
        assert_eq!(
            (
                glyph.width,
                glyph.height,
                glyph.left,
                glyph.top,
                glyph.color
            ),
            (9, 17, 0, 0, false)
        );
        let mut texture = Texture::default();
        texture.apply(&mut cache);
        assert_eq!(texture.cut(glyph), sprite::sprite('─', 9, 17, 1).unwrap());
        assert_eq!(
            cache.glyph('─', None, PLAIN, 1, 2),
            Some(glyph),
            "one picture for every style and room"
        );
        // A mark on a line would take it out of the font, where lines do not join.
        assert_eq!(cache.glyph('─', Some("─\u{301}"), PLAIN, 1, 1), Some(glyph));
        assert!(cache.take_uploads().is_empty());
    }

    #[test]
    fn a_sprite_is_as_thick_as_the_cell_asks() {
        let config = FontConfig {
            family: "Menlo".into(),
            style: "Regular".into(),
            fallback: vec![],
            ..FontConfig::default()
        };
        let mut cache = GlyphCache::new(Fonts::load(&config, 2.0).0);
        assert_eq!(cache.metrics().stroke, 2);
        let glyph = cache.glyph('┼', None, PLAIN, 1, 1).unwrap();
        let mut texture = Texture::default();
        texture.apply(&mut cache);
        assert_eq!(texture.cut(glyph), sprite::sprite('┼', 17, 33, 2).unwrap());
    }

    #[test]
    fn blanks_have_no_glyph() {
        let mut cache = cache();
        assert_eq!(cache.glyph(' ', None, PLAIN, 1, 1), None);
        assert_eq!(cache.glyph('\u{378}', None, PLAIN, 1, 1), None);
        assert!(cache.take_uploads().is_empty());
        assert_eq!(cache.blanks(), 2);
        assert_eq!(cache.glyph(' ', None, PLAIN, 1, 2), None);
        assert_eq!(cache.glyph('\u{378}', None, PLAIN, 1, 1), None);
        assert_eq!(cache.blanks(), 2, "asked again, the answer is known");
    }

    #[test]
    fn room_only_matters_for_characters_the_font_lacks() {
        let mut cache = cache();
        assert_eq!(
            cache.glyph('a', None, PLAIN, 1, 1),
            cache.glyph('a', None, PLAIN, 1, 2)
        );
        let narrow = cache.glyph('😀', None, PLAIN, 1, 1).unwrap();
        let roomy = cache.glyph('😀', None, PLAIN, 1, 2).unwrap();
        let wide = cache.glyph('😀', None, PLAIN, 2, 2).unwrap();
        assert!(narrow.width < roomy.width && narrow.width < wide.width);
        assert!(narrow.color && roomy.color && wide.color);
        assert_eq!(
            cache.take_uploads().len(),
            4,
            "the letter once, the emoji three times"
        );
        assert_eq!(cache.glyph('😀', None, PLAIN, 1, 2), Some(roomy));
        assert_eq!(cache.glyph('😀', None, PLAIN, 2, 2), Some(wide));
        assert_eq!(cache.glyph('😀', None, PLAIN, 1, 1), Some(narrow));
        assert!(cache.take_uploads().is_empty());
    }

    #[test]
    fn cells_and_room_out_of_range_are_the_nearest_allowed() {
        let mut cache = cache();
        let narrow = cache.glyph('😀', None, PLAIN, 1, 1).unwrap();
        assert_eq!(cache.glyph('😀', None, PLAIN, 0, 0), Some(narrow));
        assert_eq!(cache.glyph('😀', None, PLAIN, 1, 0), Some(narrow));
        let widest = cache.glyph('😀', None, PLAIN, 2, 3).unwrap();
        assert_eq!(cache.glyph('😀', None, PLAIN, 200, 200), Some(widest));
        assert_eq!(cache.glyph('😀', None, PLAIN, 2, 9), Some(widest));
        assert_eq!(cache.take_uploads().len(), 2);
    }

    #[test]
    fn a_cluster_is_its_own_glyph() {
        let mut cache = cache();
        let plain = cache.glyph('e', None, PLAIN, 1, 1).unwrap();
        let accented = cache.glyph('e', Some("e\u{301}"), PLAIN, 1, 1).unwrap();
        assert!(accented.top < plain.top);
        assert_eq!(
            cache.glyph('e', Some("e\u{301}"), PLAIN, 1, 1),
            Some(accented)
        );
        assert_eq!(cache.glyph('e', None, PLAIN, 1, 1), Some(plain));
        let other = cache.glyph('e', Some("e\u{308}"), PLAIN, 1, 1).unwrap();
        assert_ne!((other.x, other.y), (accented.x, accented.y));
        assert_eq!(cache.take_uploads().len(), 3);
        // Its room counts: the warning sign as an emoji is wider than its cell.
        let tight = cache.glyph('\u{26a0}', Some("\u{26a0}\u{fe0f}"), PLAIN, 1, 1);
        let free = cache.glyph('\u{26a0}', Some("\u{26a0}\u{fe0f}"), PLAIN, 1, 2);
        assert!(tight.unwrap().width < free.unwrap().width);
    }

    #[test]
    fn color_pictures_go_to_the_color_atlas() {
        let mut cache = cache();
        let glyph = cache.glyph('😀', None, PLAIN, 2, 2).unwrap();
        let uploads = cache.take_uploads();
        assert_eq!(uploads.len(), 1);
        assert!(uploads[0].color);
        assert_eq!(
            uploads[0].data.len() as u32,
            uploads[0].width * uploads[0].height * 4
        );
        assert_eq!(
            (uploads[0].x, uploads[0].y),
            (glyph.x as u32, glyph.y as u32)
        );
        // The two atlases are filled apart: each starts in its own corner.
        let letter = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        assert_eq!((letter.x, letter.y, letter.color), (0, 0, false));
        assert_eq!((glyph.x, glyph.y, glyph.color), (0, 0, true));
    }

    #[test]
    fn the_atlases_start_at_their_sizes() {
        assert_eq!(cache().atlas_sizes(), (1024, 512));
        let small = GlyphCache::with_atlas_sizes(menlo(), 32, 64);
        assert_eq!(small.atlas_sizes(), (32, 32));
        assert_eq!(small.metrics(), menlo().metrics());
        // No texture is larger than 16,384 pixels a side.
        let huge = GlyphCache::with_atlas_sizes(menlo(), 1 << 20, 1 << 21);
        assert_eq!(huge.atlas_sizes(), (16_384, 16_384));
    }

    #[test]
    fn more_glyphs_than_the_atlas_holds_are_still_drawn_right() {
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 32, 64);
        let mut texture = Texture::default();
        let letters: Vec<char> = ('!'..='~').collect();
        let mut started_over = 0;
        // Frame after frame of different text, as scrolling through a file would give.
        for frame in 0..12 {
            let wanted: Vec<char> = letters.iter().copied().skip(frame * 7).take(12).collect();
            let mut glyphs;
            loop {
                cache.begin_frame();
                glyphs = wanted
                    .iter()
                    .map(|&c| (c, cache.glyph(c, None, PLAIN, 1, 1)))
                    .collect::<Vec<_>>();
                if !cache.started_over() {
                    break;
                }
                started_over += 1;
            }
            texture.apply(&mut cache);
            for (c, glyph) in glyphs {
                let glyph = glyph.unwrap_or_else(|| panic!("{c:?} was dropped"));
                assert_eq!(
                    texture.cut(glyph),
                    menlo()
                        .rasterize(&c.to_string(), false, false, 1, 1)
                        .unwrap()
                        .data,
                    "{c:?} in frame {frame}"
                );
            }
        }
        assert!(
            started_over >= 2,
            "the atlas grew once and was cleared at least once"
        );
        assert_eq!(
            cache.atlas_sizes(),
            (64, 32),
            "only the atlas that was full grew"
        );
    }

    #[test]
    fn starting_over_forgets_every_picture_and_the_uploads_waiting() {
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 16, 16);
        cache.begin_frame();
        let first = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        assert!(!cache.started_over());
        // Letters until one does not fit: that one starts the atlas over.
        let mut last = first;
        for c in 'b'..='z' {
            last = cache
                .glyph(c, None, PLAIN, 1, 1)
                .expect("room, or a fresh start");
            if cache.started_over() {
                break;
            }
        }
        assert!(cache.started_over());
        assert_eq!(
            (last.x, last.y),
            (0, 0),
            "the first picture of an empty atlas"
        );
        assert_eq!(cache.atlas_sizes(), (16, 16), "as large as it may be");
        let uploads = cache.take_uploads();
        assert_eq!(uploads.len(), 1, "only what was drawn since");
        // The letter drawn first is drawn again, somewhere else.
        let again = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        assert_ne!((again.x, again.y), (first.x, first.y));
        assert_eq!(cache.take_uploads().len(), 1);
        assert!(cache.started_over(), "until the next frame begins");
        cache.begin_frame();
        assert!(!cache.started_over());
        assert_eq!(cache.glyph('a', None, PLAIN, 1, 1), Some(again));
    }

    #[test]
    fn an_atlas_grows_until_the_picture_fits() {
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 2, 64);
        cache.begin_frame();
        let glyph = cache
            .glyph('M', None, PLAIN, 1, 1)
            .expect("room after growing");
        assert!(glyph.width > 4 && glyph.height > 8);
        assert_eq!(cache.atlas_sizes(), (16, 2));
        assert!(cache.started_over());
        // An emoji is 18 pixels a side.
        let emoji = cache.glyph('😀', None, PLAIN, 2, 2);
        assert_eq!(emoji, None, "a second fresh start in one frame is not made");
        assert_eq!(cache.atlas_sizes(), (16, 2));
        cache.begin_frame();
        assert!(cache.glyph('😀', None, PLAIN, 2, 2).is_some());
        assert_eq!(cache.atlas_sizes(), (16, 32));
        // The other atlas is emptied with it: the letter is drawn again, first.
        assert!(cache.started_over());
        let again = cache.glyph('M', None, PLAIN, 1, 1).unwrap();
        assert_eq!((again.x, again.y), (0, 0));
        assert_eq!(cache.take_uploads().len(), 2);

        // It grows no larger than it may, whatever doubling gives.
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 5, 12);
        cache.begin_frame();
        assert!(cache.glyph('M', None, PLAIN, 1, 1).is_some());
        assert_eq!(cache.atlas_sizes(), (12, 5));
    }

    #[test]
    fn an_atlas_of_masks_that_is_full_empties_the_one_of_colors_too() {
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 32, 32);
        cache.begin_frame();
        let emoji = cache.glyph('😀', None, PLAIN, 2, 2).unwrap();
        assert_eq!((emoji.x, emoji.y), (0, 0));
        for c in 'a'..='z' {
            let _ = cache.glyph(c, None, PLAIN, 1, 1);
        }
        assert!(
            cache.started_over(),
            "26 letters do not fit 32 pixels square"
        );
        // The emoji was forgotten with the letters. Were it still in its atlas,
        // there would be no room for another.
        let other = cache
            .glyph('🙂', None, PLAIN, 2, 2)
            .expect("room in an emptied atlas");
        assert_eq!((other.x, other.y), (0, 0));
    }

    #[test]
    fn an_atlas_stops_growing_at_4096_pixels() {
        let config = FontConfig {
            family: "Menlo".into(),
            style: "Regular".into(),
            fallback: vec![],
            ..FontConfig::default()
        };
        // A font 2800 pixels tall: its bar is taller than 2048 pixels.
        let mut cache = GlyphCache::new(Fonts::load(&config, 200.0).0);
        cache.begin_frame();
        let bar = cache
            .glyph('|', None, PLAIN, 1, 1)
            .expect("room in the largest atlas");
        assert!(bar.height > 2048, "{}", bar.height);
        assert_eq!(cache.atlas_sizes(), (4096, 512));
        // And twice as tall: larger than any atlas.
        let mut cache = GlyphCache::new(Fonts::load(&config, 400.0).0);
        cache.begin_frame();
        assert_eq!(cache.glyph('|', None, PLAIN, 1, 1), None);
        assert_eq!(cache.atlas_sizes(), (1024, 512));
        assert!(!cache.started_over());
    }

    #[test]
    fn what_cannot_be_drawn_is_not_remembered_without_limit() {
        let mut cache = cache();
        cache.begin_frame();
        let letter = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        // 20,480 characters nobody has assigned: no font draws any of them.
        for c in '\u{e1000}'..='\u{e5fff}' {
            assert_eq!(cache.glyph(c, None, PLAIN, 1, 1), None);
        }
        assert!(
            cache.blanks() > 0 && cache.blanks() <= MAX_BLANKS,
            "{}",
            cache.blanks()
        );
        assert!(!cache.started_over(), "pictures are not thrown away for it");
        assert_eq!(cache.glyph('a', None, PLAIN, 1, 1), Some(letter));
        assert_eq!(cache.take_uploads().len(), 1);
    }

    #[test]
    fn pictures_are_not_remembered_without_limit() {
        // Small pictures by the million would fit an atlas.
        let mut cache = cache();
        cache.limit = 5;
        cache.begin_frame();
        let first = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        for c in 'b'..='e' {
            cache.glyph(c, None, PLAIN, 1, 1).unwrap();
        }
        assert!(!cache.started_over());
        let sixth = cache.glyph('f', None, PLAIN, 1, 1).expect("a fresh start");
        assert!(cache.started_over());
        assert_eq!((sixth.x, sixth.y), (0, 0));
        assert_eq!(cache.atlas_sizes(), (1024, 512), "no atlas was full");
        assert_eq!(cache.take_uploads().len(), 1);
        assert_eq!(
            cache.glyph('a', None, PLAIN, 1, 1).map(|g| g.x),
            Some(sixth.width)
        );
        let _ = first;
    }

    #[test]
    fn a_frame_that_cannot_fit_at_all_drops_glyphs_instead_of_looping() {
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 16, 16);
        cache.begin_frame();
        let first: Vec<bool> = ('a'..='z')
            .map(|c| cache.glyph(c, None, PLAIN, 1, 1).is_some())
            .collect();
        assert!(cache.started_over());
        cache.begin_frame();
        let second: Vec<bool> = ('a'..='z')
            .map(|c| cache.glyph(c, None, PLAIN, 1, 1).is_some())
            .collect();
        assert!(second.iter().any(|&some| some) && second.iter().any(|&some| !some));
        assert!(first.iter().any(|&some| !some));
        // What was dropped is not taken for a blank: it is drawn when there is room.
        assert_eq!(cache.blanks(), 0);
        let mut tiny = GlyphCache::with_atlas_sizes(menlo(), 4, 4);
        tiny.begin_frame();
        assert_eq!(
            tiny.glyph('M', None, PLAIN, 1, 1),
            None,
            "larger than the largest atlas"
        );
        assert!(!tiny.started_over(), "nothing is thrown away for it");
        assert_eq!(tiny.blanks(), 1, "it never will fit");
        assert!(tiny.glyph('.', None, PLAIN, 1, 1).is_some());
    }
}

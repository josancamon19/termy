//! Glyph pictures, drawn once and kept in two atlases.

use std::collections::HashMap;
use std::time::{Duration, Instant};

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

/// How many characters and clusters are remembered as having nothing to draw before
/// any is forgotten: a program can print every character there is. What the last
/// frame asked for is not forgotten, however much it is: see
/// [`GlyphCache::begin_frame`].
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
    // Uncombined ASCII in the primary face has only four possible styles.
    ascii: Box<[[Option<Glyph>; 128]; 4]>,
    ascii_len: usize,
    pictures: HashMap<Key, Glyph>,
    /// What has nothing to draw, each with the frame that last asked for it.
    blanks: HashMap<Key, u32>,
    /// How many of them are remembered before any is forgotten.
    blank_room: usize,
    /// How many of them the frame being built has asked for.
    blanks_asked: usize,
    /// Counts the frames.
    frame: u32,
    /// How many pictures are remembered at most.
    limit: usize,
    uploads: Vec<Upload>,
    started_over: bool,
    /// How many times a picture had to be made, or found not to exist.
    made: usize,
    /// How long a frame has for that: see [`GlyphCache::give`].
    time: Option<Duration>,
    /// When that time is over for the frame being built.
    until: Option<Instant>,
    /// The frame being built has had a picture made for it.
    begun: bool,
    /// The frame being built went without a picture for want of time.
    left_out: bool,
    /// What time it is: the system's clock, except in tests.
    clock: fn() -> Instant,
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

impl Style {
    fn index(self) -> usize {
        usize::from(self.bold) | (usize::from(self.italic) << 1)
    }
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
            ascii: Box::new([[None; 128]; 4]),
            ascii_len: 0,
            pictures: HashMap::new(),
            blanks: HashMap::new(),
            blank_room: MAX_BLANKS,
            blanks_asked: 0,
            frame: 0,
            limit: MAX_GLYPHS,
            uploads: Vec::new(),
            started_over: false,
            made: 0,
            time: None,
            until: None,
            begun: false,
            left_out: false,
            clock: Instant::now,
        }
    }

    pub fn metrics(&self) -> Metrics {
        self.fonts.metrics()
    }

    /// The sizes of the atlas of masks and of the atlas of pictures in color.
    pub fn atlas_sizes(&self) -> (u32, u32) {
        (self.masks.size(), self.colors.size())
    }

    /// Gives the frame about to be built `time` for the pictures that have to be
    /// made first, and those that have to be found not to exist: `None` is as long
    /// as they take. A program can print every character there is, and asking the
    /// system which font has one takes some ten thousand times as long as looking
    /// up the answer.
    ///
    /// When its time is over the frame goes without the pictures not made yet,
    /// and [`GlyphCache::left_out`] says so; they are not remembered as having
    /// nothing to draw, so the next frame goes on where this one stopped. A frame
    /// has one picture made whatever time it is, so that drawing a screen again
    /// and again ends with all of it drawn.
    pub fn give(&mut self, time: Option<Duration>) {
        self.time = time;
        self.until = self.end();
        self.begun = false;
        self.left_out = false;
    }

    /// When a frame that begins now has had its time: never, if that is more time
    /// than the clock counts.
    fn end(&self) -> Option<Instant> {
        (self.clock)().checked_add(self.time?)
    }

    /// Whether the frame went without a picture for want of time since the time
    /// was given: it is to be built again.
    pub fn left_out(&self) -> bool {
        self.left_out
    }

    /// Whether the frame has time to have one more picture made. Once it has not,
    /// it has not for the rest of the frame.
    fn in_time(&mut self) -> bool {
        if !self.left_out {
            let over = |until: Instant| (self.clock)() >= until;
            self.left_out = self.begun && self.until.is_some_and(over);
            self.begun = true;
        }
        !self.left_out
    }

    /// Begins a frame: every glyph asked for until the next call belongs to it.
    ///
    /// What has nothing to draw is remembered as long as frames ask for it: a screen
    /// full of characters no font has is looked up frame after frame, and the fonts
    /// are asked about it once. The rest is forgotten when there are `MAX_BLANKS`
    /// of them and twice what the last frame asked for, so there are never more
    /// than `MAX_BLANKS` and three times what a frame asks for.
    pub fn begin_frame(&mut self) {
        self.started_over = false;
        let room = self.blank_room.max(self.blanks_asked.saturating_mul(2));
        if self.blanks.len() >= room {
            let last = self.frame;
            self.blanks.retain(|_, asked| *asked == last);
        }
        self.frame = self.frame.wrapping_add(1);
        self.blanks_asked = 0;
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

    /// How many times a picture had to be made, or found not to exist.
    #[cfg(test)]
    fn made(&self) -> usize {
        self.made
    }

    /// What is remembered for a key: a glyph, nothing to draw, or no answer yet.
    fn known(&mut self, key: &Key) -> Option<Option<Glyph>> {
        if let Some(glyph) = self.pictures.get(key) {
            return Some(Some(*glyph));
        }
        let asked = self.blanks.get_mut(key)?;
        if *asked != self.frame {
            *asked = self.frame;
            self.blanks_asked += 1;
        }
        Some(None)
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
            self.blanks.insert(key, self.frame);
            self.blanks_asked += 1;
            return None;
        };
        let (width, height, color) = (bitmap.width, bitmap.height, bitmap.color);
        let full = self.ascii_len + self.pictures.len() >= self.limit;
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
            self.ascii.fill([None; 128]);
            self.ascii_len = 0;
            self.pictures.clear();
            self.uploads.clear();
            self.started_over = true;
            // Everything the frame shows has to be made again: it has its time
            // again, or it would show a part of what the frame before it showed.
            self.until = self.end();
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
        if key.cells == 0 && key.c.is_ascii() {
            self.ascii[key.style.index()][key.c as usize] = Some(glyph);
            self.ascii_len += 1;
        } else {
            self.pictures.insert(key, glyph);
        }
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
        if c.is_ascii() && cluster.is_none() {
            if let Some(glyph) = self.ascii[style.index()][c as usize] {
                return Some(glyph);
            }
        }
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
            if !self.in_time() {
                return None;
            }
            self.made += 1;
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
        if !self.in_time() {
            return None;
        }
        self.made += 1;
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
    use std::cell::Cell;
    use std::sync::OnceLock;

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
    fn ordinary_ascii_bypasses_the_variable_size_picture_table() {
        let mut cache = cache();
        for c in '!'..='~' {
            let expected = cache.glyph(c, None, PLAIN, 1, 1).unwrap();
            assert_eq!(cache.glyph(c, None, PLAIN, 1, 2), Some(expected));
        }
        assert_eq!(cache.take_uploads().len(), 94);
        assert!(
            cache.pictures.is_empty(),
            "ordinary glyphs filled the hash table"
        );
        let plain = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        let accented = cache.glyph('a', Some("a\u{301}"), PLAIN, 1, 1).unwrap();
        assert_ne!(plain, accented);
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
        cache.blank_room = 64;
        cache.begin_frame();
        let letter = cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        // Characters nobody has assigned, so no font draws any of them: frame
        // after frame of them, and never the same ones.
        let mut never_the_same = '\u{e1000}'..;
        let mut frames = |cache: &mut GlyphCache, each: usize, most: usize| {
            for _ in 0..40 {
                cache.begin_frame();
                for c in never_the_same.by_ref().take(each) {
                    assert_eq!(cache.glyph(c, None, PLAIN, 1, 1), None);
                }
                let blanks = cache.blanks();
                assert!(blanks >= each && blanks <= most, "{blanks}");
            }
        };
        // Small frames: no more than the room there is.
        frames(&mut cache, 16, 64);
        // Frames larger than that: no more than three of them.
        frames(&mut cache, 100, 300);
        // And small ones again: the large ones are forgotten.
        frames(&mut cache, 16, 300);
        assert!(cache.blanks() <= 64, "{}", cache.blanks());
        assert!(!cache.started_over(), "pictures are not thrown away for it");
        assert_eq!(cache.glyph('a', None, PLAIN, 1, 1), Some(letter));
        assert_eq!(cache.take_uploads().len(), 1);
    }

    #[test]
    fn what_a_frame_no_longer_asks_for_is_forgotten_first() {
        let mut cache = cache();
        cache.blank_room = 4;
        let ask = |cache: &mut GlyphCache, chars: &[char]| {
            cache.begin_frame();
            for &c in chars {
                assert_eq!(cache.glyph(c, None, PLAIN, 1, 1), None);
            }
            cache.made()
        };
        let [a, b, c, d, e] = [
            '\u{e1000}',
            '\u{e1001}',
            '\u{e1002}',
            '\u{e1003}',
            '\u{e1004}',
        ];
        assert_eq!(ask(&mut cache, &[a, b]), 2);
        assert_eq!(ask(&mut cache, &[c, d, e]), 5);
        // More than there is room for, but not twice what the last frame asked
        // for: nothing is forgotten.
        assert_eq!(ask(&mut cache, &[c, d, e]), 5);
        assert_eq!(cache.blanks(), 5);
        assert_eq!(ask(&mut cache, &[c]), 5);
        assert_eq!(cache.blanks(), 5);
        // Now it is: all goes that the last frame did not ask for.
        assert_eq!(ask(&mut cache, &[c]), 5);
        assert_eq!(cache.blanks(), 1);
        assert_eq!(ask(&mut cache, &[a, c]), 6, "only `a` is asked about again");
    }

    #[test]
    fn a_screen_is_asked_about_once_however_much_of_it_cannot_be_drawn() {
        // More characters nobody has assigned than are remembered at least, as a
        // screen full of them has: no font draws any of them.
        let screen: Vec<char> = ('\u{e1000}'..).take(MAX_BLANKS + 4096).collect();
        let mut cache = cache();
        let draw = |cache: &mut GlyphCache| {
            cache.begin_frame();
            for &c in &screen {
                assert_eq!(cache.glyph(c, None, PLAIN, 1, 1), None);
            }
        };
        draw(&mut cache);
        assert_eq!(cache.made(), screen.len());
        for _ in 0..3 {
            draw(&mut cache);
        }
        assert_eq!(
            cache.made(),
            screen.len(),
            "no later frame asks the fonts again"
        );
    }

    thread_local! {
        /// How far ahead of its start the clock of this thread's test is.
        static AHEAD: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    /// A clock that stands still until `pass` moves it.
    fn clock() -> Instant {
        static START: OnceLock<Instant> = OnceLock::new();
        *START.get_or_init(Instant::now) + AHEAD.get()
    }

    fn pass(time: Duration) {
        AHEAD.set(AHEAD.get() + time);
    }

    const MS: Duration = Duration::from_millis(1);
    /// No font has it.
    const NOBODYS: char = '\u{e1000}';

    #[test]
    fn a_frame_makes_pictures_while_it_has_time() {
        let mut cache = cache();
        cache.clock = clock;
        cache.give(Some(8 * MS));
        cache.begin_frame();
        assert!(cache.glyph('a', None, PLAIN, 1, 1).is_some());
        pass(7 * MS);
        assert!(cache.glyph('b', None, PLAIN, 1, 1).is_some());
        assert!(!cache.left_out());
        pass(MS);
        // Its time is over: what is not made yet is left out, and not for good.
        assert_eq!(cache.glyph('c', None, PLAIN, 1, 1), None);
        assert_eq!(cache.glyph('─', None, PLAIN, 1, 1), None, "a sprite too");
        assert_eq!(cache.glyph(NOBODYS, None, PLAIN, 1, 1), None);
        assert!(cache.left_out());
        assert_eq!((cache.made(), cache.blanks()), (2, 0));
        assert!(
            cache.glyph('a', None, PLAIN, 1, 1).is_some(),
            "what is made already takes no time"
        );

        // The next frame has its own time.
        cache.give(Some(8 * MS));
        cache.begin_frame();
        assert!(!cache.left_out());
        assert!(cache.glyph('c', None, PLAIN, 1, 1).is_some());
        assert!(cache.glyph('─', None, PLAIN, 1, 1).is_some());
        assert_eq!(cache.glyph(NOBODYS, None, PLAIN, 1, 1), None);
        assert_eq!(cache.blanks(), 1, "now it is known to have no picture");
        assert!(!cache.left_out());
    }

    #[test]
    fn a_frame_without_time_makes_one_picture() {
        // Or drawing again and again would never end with everything drawn.
        let mut cache = cache();
        cache.clock = clock;
        for frame in 1..=3 {
            cache.give(Some(Duration::ZERO));
            cache.begin_frame();
            let drawn = ['a', 'b', 'c'].map(|c| cache.glyph(c, None, PLAIN, 1, 1).is_some());
            assert_eq!(drawn, [true, frame >= 2, frame >= 3]);
            assert_eq!(cache.made(), frame);
            assert_eq!(cache.left_out(), frame < 3);
        }
    }

    #[test]
    fn a_frame_with_all_the_time_leaves_nothing_out() {
        let hour = Duration::from_secs(3600);
        // A cache that was given no time has all of it, and so has one given more
        // than a clock counts.
        for time in [None, Some(None), Some(Some(Duration::MAX))] {
            let mut cache = cache();
            cache.clock = clock;
            if let Some(time) = time {
                cache.give(time);
            }
            cache.begin_frame();
            for c in 'a'..='e' {
                pass(hour);
                assert!(cache.glyph(c, None, PLAIN, 1, 1).is_some());
            }
            assert!(!cache.left_out());
        }
    }

    #[test]
    fn a_fresh_start_gives_the_frame_its_time_again() {
        // Everything on the screen has to be made again: in what is left of its
        // time the frame would show a part of what it showed before.
        let mut cache = cache();
        cache.clock = clock;
        cache.limit = 2;
        cache.give(Some(8 * MS));
        cache.begin_frame();
        cache.glyph('a', None, PLAIN, 1, 1).unwrap();
        cache.glyph('b', None, PLAIN, 1, 1).unwrap();
        pass(7 * MS);
        cache.glyph('c', None, PLAIN, 1, 1).expect("a fresh start");
        assert!(cache.started_over());
        pass(7 * MS);
        assert!(cache.glyph('a', None, PLAIN, 1, 1).is_some(), "made again");
        assert!(!cache.left_out());
        pass(MS);
        assert_eq!(cache.glyph('b', None, PLAIN, 1, 1), None);
        assert!(cache.left_out());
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

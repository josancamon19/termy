//! Turning a screen into pixels.

pub mod atlas;
pub mod font;
pub mod frame;
pub mod geometry;
pub mod glyphs;
pub mod metal;
pub mod png;
pub mod sprite;

use std::time::Duration;

use objc2::rc::Retained;

use crate::config::{Colors, Config, Rgb};
use crate::session::Snapshot;
use font::{Fonts, Metrics};
use frame::{Frame, Look};
use glyphs::GlyphCache;
use metal::Gpu;

pub use geometry::Geometry;
pub use metal::{CommandBuffer, Device, Image, Texture};
pub use png::{pixels_of, read_png, write_png};

/// How long a frame drawn for a window takes at most over the pictures of
/// characters it has not drawn before: see [`Renderer::draw`]. A screen of a
/// few hundred different characters is made in less, so most are whole in their
/// first frame; a frame that takes this long as well as its usual time still
/// comes a hundred times a second.
pub const NEW_PICTURES: Duration = Duration::from_millis(8);

/// What a window adds to what a screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    /// `false` while a blinking cursor is off.
    pub cursor_shown: bool,
    /// Whether the window has the keyboard.
    pub focused: bool,
}

impl Default for View {
    fn default() -> View {
        View {
            cursor_shown: true,
            focused: true,
        }
    }
}

/// Draws screens with one config at one scale. It can be made on one thread and
/// handed to another, and is used by one thread at a time.
pub struct Renderer {
    cache: GlyphCache,
    gpu: Gpu,
    /// The lists of the frame drawn last, kept for their memory.
    frame: Frame,
    rows: frame::Rows,
    /// Empty pixels left and right of the cells, and above and below them.
    padding: (u32, u32),
    cursor: Rgb,
    cursor_text: Rgb,
    selection: Rgb,
    selection_text: Rgb,
}

// SAFETY: what a renderer keeps between calls may be used from any thread, one at a
// time: Metal's device, command queue, pipeline states, textures and buffers, and
// CoreText's fonts, are made for that (Apple documents them as thread-safe), and the
// rest is plain Rust data that is `Send`. What may not be (a command buffer being
// encoded, an encoder) lives only inside a call. The command buffers retained across calls
// are only checked and waited for, which any thread may do. `Sync` is not
// claimed: no two threads use one renderer at once.
unsafe impl Send for Renderer {}

impl Renderer {
    /// Loads the fonts of `config` at `scale` pixels a point and sets up the GPU.
    /// The second value is a sentence for the user when the font is not what they
    /// asked for; `Err` says in a sentence why nothing can be drawn.
    pub fn new(config: &Config, scale: f32) -> Result<(Renderer, Option<String>), String> {
        let (fonts, warning) = Fonts::load(&config.font, scale);
        Ok((Self::from_fonts(config, scale, fonts)?, warning))
    }

    /// Reuse the very same faces used to size a new terminal.
    pub fn from_fonts(config: &Config, scale: f32, fonts: Fonts) -> Result<Renderer, String> {
        let pixels = |points: f32| (points * scale).round() as u32;
        let renderer = Renderer {
            cache: GlyphCache::new(fonts),
            gpu: Gpu::new()?,
            frame: Frame::default(),
            rows: frame::Rows::default(),
            padding: (
                pixels(config.window.padding[0]),
                pixels(config.window.padding[1]),
            ),
            cursor: config.colors.cursor,
            cursor_text: config.colors.cursor_text,
            selection: config.colors.selection,
            selection_text: selection_text(&config.colors),
        };
        Ok(renderer)
    }

    /// Takes the colors a renderer has of its own (the cursor's and the selection's)
    /// from `colors`; the others come with each screen.
    pub fn set_colors(&mut self, colors: &Colors) {
        self.cursor = colors.cursor;
        self.cursor_text = colors.cursor_text;
        self.selection = colors.selection;
        self.selection_text = selection_text(colors);
    }

    pub fn metrics(&self) -> Metrics {
        self.cache.metrics()
    }

    /// Where the cells are in what this renderer draws.
    pub fn geometry(&self) -> Geometry {
        let metrics = self.metrics();
        Geometry {
            cell: (metrics.cell_width, metrics.cell_height),
            padding: self.padding,
        }
    }

    /// The size in pixels of the picture of `cols` by `rows` cells.
    pub fn size_for(&self, cols: usize, rows: usize) -> (u32, u32) {
        self.geometry().size_for(cols, rows)
    }

    /// The GPU that draws. A window's layer is given it, and then hands out the
    /// textures that [`Renderer::draw`] draws into.
    pub fn device(&self) -> &Device {
        self.gpu.device()
    }

    /// The picture of a screen. `Err` says in a sentence why there is none: the
    /// screen is larger than a picture can be, or the GPU did not draw.
    pub fn image(&mut self, snapshot: &Snapshot, view: View) -> Result<Image, String> {
        self.prepare(snapshot, view, None, &[]);
        self.gpu.render(&self.frame)
    }

    /// Commands that draw a screen into `target`: a texture of [`Renderer::device`]
    /// that can be drawn into, with a byte each of blue, green, red and alpha a
    /// pixel (`BGRA8Unorm`). The screen is drawn from the top left corner; what
    /// does not fit is cut off, and what it leaves free has the background's color.
    ///
    /// The commands are to be committed or dropped before anything else is drawn:
    /// see [`Gpu::encode`]. `None` when `target` is no such texture, or the GPU
    /// takes no commands.
    ///
    /// A character that was not drawn before has its picture made first, and a
    /// program can print every character there is: past [`NEW_PICTURES`] of
    /// that, the frame leaves out the characters whose pictures are not made yet,
    /// and [`Renderer::unfinished`] says so. A window draws again then, and so
    /// stays as quick to answer as it was.
    pub fn draw(
        &mut self,
        snapshot: &Snapshot,
        view: View,
        target: &Texture,
    ) -> Option<Retained<CommandBuffer>> {
        self.draw_window(snapshot, view, target, &[])
    }

    /// As [Self::draw], with a damage hint per visible row. Unknown or full
    /// damage takes the uncached path. No drawable contents are assumed.
    pub fn draw_window(
        &mut self,
        snapshot: &Snapshot,
        view: View,
        target: &Texture,
        damage: &[bool],
    ) -> Option<Retained<CommandBuffer>> {
        self.prepare(snapshot, view, Some(NEW_PICTURES), damage);
        self.gpu.encode(&self.frame, target)
    }

    /// Whether the screen drawn last was drawn without some of its characters for
    /// want of time: drawn again, it shows more of them, and in the end all.
    /// [`Renderer::image`] takes the time there is and leaves none out.
    pub fn unfinished(&self) -> bool {
        self.cache.left_out()
    }

    /// Builds the frame of a screen and gives the GPU the glyphs it needs. `time`
    /// is that of [`GlyphCache::give`].
    fn prepare(
        &mut self,
        snapshot: &Snapshot,
        view: View,
        time: Option<Duration>,
        damage: &[bool],
    ) {
        let look = Look {
            metrics: self.metrics(),
            padding: self.padding,
            cursor: self.cursor,
            cursor_text: self.cursor_text,
            selection: self.selection,
            selection_text: self.selection_text,
            cursor_shown: view.cursor_shown,
            focused: view.focused,
        };
        self.cache.give(time);
        settle(
            &mut self.cache,
            snapshot,
            &look,
            &mut self.frame,
            &mut self.rows,
            damage,
        );
        let uploads = self.cache.take_uploads();
        self.gpu.upload(self.cache.atlas_sizes(), &uploads);
    }
}

/// Builds `frame`, and again when the cache started over while it was built: glyphs
/// handed out before that are no longer where the frame says. Says how many times
/// it was built.
///
/// While an atlas grew, the next time may find room for everything; an atlas grows
/// a few times in the life of a cache. Once the atlases were emptied and none
/// grew, the frame is built one last time without a fresh start, which leaves out
/// the glyphs that find no room: a screen with more glyphs than the atlases hold
/// is drawn without some of them, and never with one in the place of another.
fn settle(
    cache: &mut GlyphCache,
    snapshot: &Snapshot,
    look: &Look,
    frame: &mut Frame,
    rows: &mut frame::Rows,
    damage: &[bool],
) -> usize {
    let partial = damage.len() == snapshot.rows
        && snapshot.cols.saturating_mul(snapshot.rows) <= 100_000
        && damage.contains(&false);
    let mut built = 0;
    loop {
        let sizes = cache.atlas_sizes();
        cache.begin_frame();
        frame::build_rows(
            snapshot,
            look,
            cache,
            frame,
            partial.then_some((&mut *rows, damage)),
        );
        if cache.started_over() || cache.left_out() {
            *rows = frame::Rows::default();
        }
        built += 1;
        if !cache.started_over() {
            return built;
        }
        if cache.atlas_sizes() == sizes {
            break;
        }
    }
    frame::build(snapshot, look, cache, frame);
    built + 1
}

/// The color of selected text whose own would not stand out: whichever of the
/// theme's foreground and background stands out more against the selection's.
fn selection_text(colors: &Colors) -> Rgb {
    let against = |color| frame::contrast(color, colors.selection);
    if against(colors.foreground) >= against(colors.background) {
        colors.foreground
    } else {
        colors.background
    }
}

#[cfg(test)]
mod tests {
    use super::glyphs::{GlyphSource, Style};
    use super::*;
    use crate::config::{Colors, CursorConfig, FontConfig};
    use crate::session::palette::Palette;
    use crate::session::replay_snapshot;

    fn menlo() -> Fonts {
        let config = FontConfig {
            family: "Menlo".into(),
            style: "Regular".into(),
            fallback: Vec::new(),
            ..FontConfig::default()
        };
        Fonts::load(&config, 1.0).0
    }

    fn letters() -> Snapshot {
        let palette = Palette::from_config(&Colors::default());
        let cursor = CursorConfig::default();
        replay_snapshot(b"abcdefghijklmnopqrstuvwxyz", 40, 2, 0, &palette, cursor)
    }

    #[test]
    fn the_text_of_a_selection_is_whichever_stands_out_more() {
        let theme = Colors::default();
        assert_eq!(selection_text(&theme), theme.foreground);
        // A theme whose foreground is the selection's color takes its background.
        let light = Colors {
            selection: theme.foreground,
            ..theme.clone()
        };
        assert_eq!(selection_text(&light), theme.background);
    }

    fn look(cache: &GlyphCache) -> Look {
        let colors = Colors::default();
        Look {
            metrics: cache.metrics(),
            padding: (0, 0),
            cursor: colors.cursor,
            cursor_text: colors.cursor_text,
            selection: colors.selection,
            selection_text: selection_text(&colors),
            cursor_shown: false,
            focused: true,
        }
    }

    #[test]
    fn a_frame_is_built_again_when_the_cache_started_over() {
        // An atlas of 16 pixels holds a letter or two; at 64, which it may grow to,
        // it holds the alphabet. It doubles once each time the frame is built: the
        // first time to 32, the second to 64, and the third time nothing moves.
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 16, 64);
        let (snapshot, look) = (letters(), look(&cache));
        let mut frame = Frame::default();
        assert_eq!(
            settle(
                &mut cache,
                &snapshot,
                &look,
                &mut frame,
                &mut frame::Rows::default(),
                &[]
            ),
            3
        );
        assert!(!cache.started_over());
        assert_eq!(cache.atlas_sizes().0, 64);
        // Every letter has a place of its own in the atlas.
        let mut places: Vec<(u16, u16)> = frame.glyphs.iter().map(|q| (q.u, q.v)).collect();
        assert_eq!(places.len(), 26);
        places.sort_unstable();
        places.dedup();
        assert_eq!(
            places.len(),
            26,
            "letters that share a place: {:?}",
            frame.glyphs
        );
        assert_eq!(cache.take_uploads().len(), 26);
        // Once more, and nothing changes.
        let before = frame.clone();
        assert_eq!(
            settle(
                &mut cache,
                &snapshot,
                &look,
                &mut frame,
                &mut frame::Rows::default(),
                &[]
            ),
            1
        );
        assert_eq!(frame, before);
        assert!(cache.take_uploads().is_empty());
    }

    #[test]
    fn a_screen_with_more_glyphs_than_fit_goes_without_some_and_shows_none_in_the_place_of_another()
    {
        // How many of these characters an atlas of 32 pixels holds.
        let all: Vec<char> = ('!'..='~').collect();
        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 32, 32);
        let holds = all
            .iter()
            .position(|&c| {
                cache.glyph(c, None, Style::default(), 1, 0);
                cache.started_over()
            })
            .expect("an atlas this small is full before the characters run out");
        assert!(holds >= 4, "{holds}");
        // Half as many again: when they are drawn the first time, the atlas is
        // emptied on the way, and what follows leaves room.
        let shown = &all[..holds + holds / 2];
        let text: String = shown.iter().collect();
        let palette = Palette::from_config(&Colors::default());
        let snapshot = replay_snapshot(
            text.as_bytes(),
            100,
            2,
            0,
            &palette,
            CursorConfig::default(),
        );

        let mut cache = GlyphCache::with_atlas_sizes(menlo(), 32, 32);
        let look = look(&cache);
        let mut frame = Frame::default();
        assert_eq!(
            settle(
                &mut cache,
                &snapshot,
                &look,
                &mut frame,
                &mut frame::Rows::default(),
                &[]
            ),
            2
        );
        assert!(cache.started_over());
        assert_eq!(cache.atlas_sizes(), (32, 32));
        // Every glyph of the frame is where the cache has that character now.
        let width = i32::from(look.metrics.cell_width as u16);
        let mut drawn: Vec<(i32, u16, u16)> = frame
            .glyphs
            .iter()
            .map(|quad| (i32::from(quad.x), quad.u, quad.v))
            .collect();
        let mut kept = Vec::new();
        for (col, &c) in shown.iter().enumerate() {
            if let Some(glyph) = cache.glyph(c, None, Style::default(), 1, 0) {
                kept.push((col as i32 * width + i32::from(glyph.left), glyph.x, glyph.y));
            }
        }
        drawn.sort_unstable();
        kept.sort_unstable();
        assert_eq!(drawn, kept);
        // Those that came last, and of the others as many as had room.
        assert!(
            drawn.len() > holds / 2 && drawn.len() < shown.len(),
            "{}",
            drawn.len()
        );
        let last = (shown.len() as i32 - 1) * width;
        assert!(
            drawn.iter().any(|&(x, _, _)| (x - last).abs() < width),
            "{drawn:?}"
        );
    }

    #[test]
    fn a_view_shows_a_focused_window_with_its_cursor_unless_told_otherwise() {
        let view = View::default();
        assert!(view.cursor_shown && view.focused);
    }
}

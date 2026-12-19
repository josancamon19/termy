//! The layer a window shows: where finished frames go.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::NSView;
use objc2_foundation::CGSize;
use objc2_metal::{MTLCommandBuffer, MTLPixelFormat};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer, kCAGravityBottomLeft, kCAGravityTopLeft};

use crate::render::{CommandBuffer, Device, Texture};

/// A layer that shows what is drawn into its textures: four bytes a pixel (blue,
/// green, red, alpha), and a frame shown as soon as it is presented rather than
/// held for the display. As the system makes it, such a layer is opaque and takes
/// its colors for sRGB, which is what the colors of a config are.
pub struct Layer {
    layer: Retained<CAMetalLayer>,
}

impl Layer {
    /// A layer that draws with `device` at `size` pixels, in no view yet. `scale`
    /// is the pixels a point of the display it will be on.
    pub fn new(device: &Device, size: (u32, u32), scale: f64) -> Layer {
        // SAFETY: a new layer that nothing else has seen is given its device and
        // the kind of its pixels.
        let layer = unsafe {
            let layer = CAMetalLayer::new();
            layer.setDevice(Some(device));
            layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            layer.setFramebufferOnly(true);
            layer.setDisplaySyncEnabled(false);
            layer
        };
        let layer = Layer { layer };
        layer.resize(size, scale);
        layer
    }

    /// Makes `view` show this layer.
    ///
    /// # Safety
    ///
    /// `view` is a live `NSView` and this is the main thread.
    pub unsafe fn attach(&self, view: NonNull<c_void>) {
        // SAFETY: the caller's promise.
        let view: &NSView = unsafe { view.cast::<NSView>().as_ref() };
        // The layer first and the wish for one after: the view then hosts this
        // layer and leaves it alone, where it would otherwise manage one itself.
        // SAFETY: a Metal layer is a layer.
        unsafe { view.setLayer(Some(&self.layer)) };
        view.setWantsLayer(true);
        // The view has flipped the layer if it is flipped itself.
        self.keep_frames_at_top_left();
    }

    /// Gives the layer another size in pixels and another scale. A size with a
    /// zero in it is no size for a layer: the call is ignored.
    pub fn resize(&self, size: (u32, u32), scale: f64) {
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        let size = CGSize::new(size.0.into(), size.1.into());
        // SAFETY: a size of whole pixels, more than none each way.
        unsafe { self.layer.setDrawableSize(size) };
        if scale.is_finite() && scale > 0.0 {
            self.layer.setContentsScale(scale);
        }
        self.keep_frames_at_top_left();
    }

    /// A frame drawn for another size than the layer's, as the last one is while a
    /// window is being resized, is shown as it is at the top left, not stretched to
    /// the layer. A flipped layer, as that of a flipped view (winit's), has its top
    /// at its smallest y, which Core Animation calls the bottom.
    fn keep_frames_at_top_left(&self) {
        // SAFETY: constants of Core Animation.
        let gravity = unsafe {
            if self.layer.isGeometryFlipped() {
                kCAGravityBottomLeft
            } else {
                kCAGravityTopLeft
            }
        };
        self.layer.setContentsGravity(gravity);
    }

    /// The size in pixels of the textures the layer gives out.
    pub fn size(&self) -> (u32, u32) {
        // SAFETY: reads a property.
        let size = unsafe { self.layer.drawableSize() };
        (size.width as u32, size.height as u32)
    }

    /// The next texture to draw into. `None` when the system has none to give:
    /// the frame is then skipped.
    pub fn next(&self) -> Option<Drawable> {
        // SAFETY: asks the layer, which has its device and its size.
        let drawable = autoreleasepool(|_| unsafe { self.layer.nextDrawable() })?;
        Some(Drawable { drawable })
    }

    /// The same layer with textures that can be read back, for pictures and tests.
    /// It costs the system a way to show them faster.
    pub fn readable(self) -> Layer {
        // SAFETY: sets a property.
        unsafe { self.layer.setFramebufferOnly(false) };
        self
    }
}

/// One texture of a layer, to be drawn into and presented, or dropped.
pub struct Drawable {
    drawable: Retained<ProtocolObject<dyn CAMetalDrawable>>,
}

impl Drawable {
    /// The texture to draw into.
    pub fn texture(&self) -> Retained<Texture> {
        // SAFETY: a drawable has its texture for as long as it lives.
        unsafe { self.drawable.texture() }
    }

    /// Has `commands` show this drawable when they are done, and sends them to
    /// the GPU.
    pub fn present(self, commands: &CommandBuffer) {
        commands.presentDrawable(ProtocolObject::from_ref(&*self.drawable));
        commands.commit();
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::NonNull;

    use core_graphics::color_space::{CGColorSpace, kCGColorSpaceSRGB};
    use foreign_types::ForeignType;
    use objc2::{Encoding, RefEncode, msg_send};
    use objc2_metal::{
        MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLDevice, MTLOrigin,
        MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
    };

    use super::*;
    use crate::config::{Colors, Config, CursorConfig};
    use crate::render::{Renderer, View};
    use crate::session::palette::Palette;
    use crate::session::replay_snapshot;

    /// A renderer with a font every Mac has.
    fn renderer() -> Renderer {
        let mut config = Config::default();
        config.font.family = "Menlo".into();
        config.font.style = "Regular".into();
        config.font.fallback.clear();
        Renderer::new(&config, 1.0).unwrap().0
    }

    fn size_of(texture: &Texture) -> (usize, usize) {
        (texture.width(), texture.height())
    }

    /// A color space of CoreGraphics as Objective-C sees it: a struct it cannot
    /// look into.
    #[repr(C)]
    struct ColorSpace {
        _opaque: [u8; 0],
    }

    // SAFETY: a `CGColorSpaceRef` is a pointer to the opaque struct `CGColorSpace`.
    unsafe impl RefEncode for ColorSpace {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColorSpace", &[]));
    }

    /// The layer is not told its color space or that it is opaque: the system
    /// makes it so. Should a system not, every color of the palette would be more
    /// vivid than written on a display with more colors than sRGB, and this says so.
    #[test]
    fn a_layer_takes_its_colors_for_srgb() {
        let renderer = renderer();
        let layer = Layer::new(renderer.device(), (300, 200), 1.0);
        // SAFETY: `colorspace` returns a `CGColorSpaceRef` that the layer keeps.
        let space: *const ColorSpace = unsafe { msg_send![&*layer.layer, colorspace] };
        assert!(!space.is_null(), "the layer has no color space");
        // SAFETY: the name is a constant of CoreGraphics.
        let srgb = CGColorSpace::create_with_name(unsafe { kCGColorSpaceSRGB }).unwrap();
        // SAFETY: both are live color spaces, which are CoreFoundation objects.
        let same = unsafe {
            core_foundation::base::CFEqual(
                space.cast(),
                srgb.as_ptr().cast::<c_void>().cast_const(),
            )
        };
        assert_ne!(same, 0, "not sRGB");
        assert!(layer.layer.isOpaque());
    }

    /// A frame is never stretched to the window: while a window is being resized and
    /// the frame of its new size is not there yet, the last one stays as it was
    /// drawn, at the top left. A flipped layer (AppKit flips the layer of a flipped
    /// view, which winit's is) has its top at its smallest y, which Core Animation
    /// calls the bottom.
    #[test]
    fn a_layer_keeps_its_frame_at_the_top_left() {
        let renderer = renderer();
        let layer = Layer::new(renderer.device(), (300, 200), 1.0);
        // SAFETY: constants of Core Animation.
        let (top_left, bottom_left) = unsafe { (kCAGravityTopLeft, kCAGravityBottomLeft) };
        assert_eq!(&*layer.layer.contentsGravity(), top_left);
        layer.layer.setGeometryFlipped(true);
        layer.resize((400, 200), 1.0);
        assert_eq!(&*layer.layer.contentsGravity(), bottom_left);
    }

    #[test]
    fn a_layer_gives_textures_of_its_size() {
        let renderer = renderer();
        let layer = Layer::new(renderer.device(), (300, 200), 1.0);
        assert_eq!(layer.size(), (300, 200));
        let drawable = layer.next().expect("a drawable");
        let texture = drawable.texture();
        assert_eq!(size_of(&texture), (300, 200));
        assert_eq!(texture.pixelFormat(), MTLPixelFormat::BGRA8Unorm);
        assert!(texture.isFramebufferOnly());
        // One that is never presented is not lost to the layer.
        drop((texture, drawable));

        layer.resize((640, 480), 2.0);
        assert_eq!(layer.size(), (640, 480));
        assert_eq!(layer.layer.contentsScale(), 2.0);
        let drawable = layer.next().expect("a drawable of the new size");
        assert_eq!(size_of(&drawable.texture()), (640, 480));
        drop(drawable);

        // A size with nothing in it is no size for a layer.
        layer.resize((0, 10), 1.0);
        layer.resize((10, 0), 1.0);
        layer.resize((0, 0), 1.0);
        assert_eq!(layer.size(), (640, 480));
        assert_eq!(layer.layer.contentsScale(), 2.0);
        // Nor is a scale that is none a scale.
        layer.resize((320, 240), 0.0);
        layer.resize((320, 240), f64::NAN);
        assert_eq!(layer.layer.contentsScale(), 2.0);
        assert_eq!(layer.size(), (320, 240));
        layer.resize((640, 480), 2.0);
        assert_eq!(
            size_of(&layer.next().expect("still a drawable").texture()),
            (640, 480)
        );
    }

    #[test]
    fn a_frame_drawn_into_a_layer_is_the_picture() {
        let mut renderer = renderer();
        let palette = Palette::from_config(&Colors::default());
        let screen = replay_snapshot(
            "in a \x1b[44m layer \x1b[0m\r\n\u{250c}\u{2500}\u{2510} \u{4e2d} \u{1f600}\r\n$ "
                .as_bytes(),
            20,
            4,
            0,
            &palette,
            CursorConfig::default(),
        );
        let size = renderer.size_for(20, 4);
        // The picture is taken first: it waits for every character, where a frame
        // leaves out those it has no time to draw for the first time.
        let image = renderer.image(&screen, View::default()).unwrap();
        assert_eq!((image.width, image.height), size);
        let layer = Layer::new(renderer.device(), size, 1.0).readable();
        let drawable = layer.next().expect("a drawable");
        let target = drawable.texture();
        assert!(!target.isFramebufferOnly());
        let commands = renderer
            .draw(&screen, View::default(), &target)
            .expect("commands that draw the screen");
        assert!(!renderer.unfinished());

        // The same commands then copy what was drawn to where the CPU can read it.
        let (width, height) = (size.0 as usize, size.1 as usize);
        // SAFETY: a plain descriptor of a texture of that size.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                width,
                height,
                false,
            )
        };
        descriptor.setStorageMode(MTLStorageMode::Shared);
        let copy = renderer
            .device()
            .newTextureWithDescriptor(&descriptor)
            .expect("a texture to copy into");
        let nowhere = MTLOrigin { x: 0, y: 0, z: 0 };
        let all = MTLSize {
            width,
            height,
            depth: 1,
        };
        let blit = commands.blitCommandEncoder().expect("an encoder");
        // SAFETY: both textures have this size and the same kind of pixels.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &target, 0, 0, nowhere, all, &copy, 0, 0, nowhere,
            );
        }
        blit.endEncoding();
        drawable.present(&commands);
        // SAFETY: presenting committed the commands, so the wait ends.
        unsafe { commands.waitUntilCompleted() };

        let mut shown = vec![0u8; width * height * 4];
        // SAFETY: `shown` has room for `height` rows of `width * 4` bytes, and the
        // texture is one the CPU reads.
        unsafe {
            copy.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                NonNull::from(shown.as_mut_slice()).cast(),
                width * 4,
                MTLRegion {
                    origin: nowhere,
                    size: all,
                },
                0,
            );
        }
        assert!(shown == image.bgra, "not the picture of the screen");
    }

    #[test]
    fn frames_can_be_presented_one_after_another() {
        let mut renderer = renderer();
        let palette = Palette::from_config(&Colors::default());
        let size = renderer.size_for(20, 4);
        let layer = Layer::new(renderer.device(), size, 1.0);
        for frame in 0..30 {
            let text = format!("frame {frame}");
            let screen =
                replay_snapshot(text.as_bytes(), 20, 4, 0, &palette, CursorConfig::default());
            let drawable = layer
                .next()
                .unwrap_or_else(|| panic!("no drawable for frame {frame}"));
            let commands = renderer
                .draw(&screen, View::default(), &drawable.texture())
                .expect("commands that draw the screen");
            drawable.present(&commands);
        }
    }
}
